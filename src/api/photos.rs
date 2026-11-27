//! Photo tools: `/api/capture-dates`, `/api/set-capture-date`, `/api/rename-by-date`, `/api/rename-batches`,
//! `/api/rename-undo`, `/api/rotate-image`.
//!
//! Nothing here re-encodes a picture. Capture dates and rotation are metadata edits made by exiftool on a private copy,
//! which replaces the original only after its decoded pixels have been checked to be identical. exiftool is handed
//! `/dev/fd/<checked folder>/<name>`, so no folder on the way can be swapped for a link while it works.
//!
//! What this edition does not do itself is handed to the Python edition: rotating PNG, WebP and HEIC (a re-encode, with
//! the original kept in the trash), and images the pixel check here cannot decode (HEIC, for one), and the Pillow
//! fallbacks Python uses where exiftool is not installed.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Query, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha1::{Digest, Sha1};

use crate::api::files::py_time;
use crate::api::state::FileLock;
use crate::api::{ok, py_dumps, JsonBody};
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::fsops;
use crate::security::names::media_kind;
use crate::security::paths::{open_checked, Guard, Want};

fn env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

static MAX_CAPTURE_FILES: LazyLock<usize> = LazyLock::new(|| env_f64("PCMANFM_MAX_CAPTURE_FILES", 50000.0) as usize);
static CAPTURE_RETRY_SECONDS: LazyLock<f64> = LazyLock::new(|| env_f64("PCMANFM_CAPTURE_RETRY_SECONDS", 600.0));
static CAPTURE_SAVE_SECONDS: LazyLock<f64> = LazyLock::new(|| env_f64("PCMANFM_CAPTURE_SAVE_SECONDS", 5.0));
static MAX_RENAME_BY_DATE: LazyLock<usize> = LazyLock::new(|| env_f64("PCMANFM_MAX_RENAME_BY_DATE", 2000.0) as usize);
static LIVE_VIDEO_MAX_BYTES: LazyLock<u64> = LazyLock::new(|| env_f64("PCMANFM_LIVE_VIDEO_MAX_MB", 40.0) as u64 * 1024 * 1024);
const RENAME_LOG_KEEP: usize = 50;

static ISO_DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})$").unwrap());
static DATE_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}--").unwrap());
static BATCH_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{14}-[0-9a-f]{8}$").unwrap());

const LIVE_STILL_EXT: &[&str] = &[".jpg", ".jpeg", ".heic", ".heif"];
pub(crate) const TAG_ROTATE_EXT: &[&str] = &[".jpg", ".jpeg", ".jpe", ".jfif", ".tif", ".tiff"];
pub(crate) const PIXEL_ROTATE_EXT: &[&str] = &[".png", ".webp", ".heic", ".heif"];
const QUICKTIME_EXT: &[&str] = &[".mov", ".mp4", ".m4v"];

fn turn_right(o: i64) -> Option<i64> {
    Some(match o {
        1 => 6,
        6 => 3,
        3 => 8,
        8 => 1,
        2 => 7,
        7 => 4,
        4 => 5,
        5 => 2,
        _ => return None,
    })
}

fn turn_left(o: i64) -> Option<i64> {
    (1..=8).find(|&k| turn_right(k) == Some(o))
}

/// os.path.splitext()'s suffix, lower-cased: "" for ".bashrc".
fn suffix(name: &str) -> String {
    let trimmed = name.trim_start_matches('.');
    match trimmed.rfind('.') {
        Some(i) => trimmed[i..].to_lowercase(),
        None => String::new(),
    }
}

fn stem_of(name: &str) -> &str {
    let lead = name.len() - name.trim_start_matches('.').len();
    match name[lead..].rfind('.') {
        Some(i) => &name[..lead + i],
        None => name,
    }
}

fn name_text(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok() || p.exists()
}

fn have_exiftool() -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("exiftool").is_file()))
}

/// A path the child sees for `name` inside the folder `dir` (kept open across exec in the child only).
fn fd_path(dir: &OwnedFd, name: &OsStr) -> OsString {
    let mut s = OsString::from(format!("/dev/fd/{}/", dir.as_raw_fd()));
    s.push(name);
    s
}

/// _exiftool(): (ok, stdout), with the folder descriptor `dir` passed on to the child; 501 when it is not installed.
fn exiftool(args: &[OsString], dir: &OwnedFd, timeout: u64) -> ApiResult<(bool, String)> {
    if !have_exiftool() {
        return Err(ApiError::new(StatusCode::NOT_IMPLEMENTED, "this needs exiftool, which is not installed on this server"));
    }
    let raw = dir.as_raw_fd();
    let mut cmd = Command::new("exiftool");
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
    // SAFETY: only async-signal-safe fcntl between fork and exec: the folder descriptor stays open in the child alone.
    unsafe {
        cmd.pre_exec(move || {
            let fd = std::os::fd::BorrowedFd::borrow_raw(raw);
            rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::empty()).map_err(std::io::Error::from)
        });
    }
    let Ok(mut child) = cmd.spawn() else { return Ok((false, String::new())) };
    let mut out = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_end(&mut buf);
        }
        buf
    });
    let end = Instant::now() + Duration::from_secs(timeout);
    let status = loop {
        if let Ok(Some(s)) = child.try_wait() {
            break Some(s);
        }
        if Instant::now() > end {
            if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
            }
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = reader.join().unwrap_or_default();
    match status {
        Some(s) => Ok((s.success(), String::from_utf8_lossy(&out).into_owned())),
        None => Ok((false, String::new())),
    }
}

/// 'YYYY-MM-DDTHH:MM:SS' or None; exiftool prints unset dates as zeros.
fn clean_date(v: Option<&Value>) -> Option<String> {
    let s: String = match v {
        Some(Value::String(s)) => s.chars().take(19).collect(),
        _ => return None,
    };
    let c = ISO_DATE.captures(&s)?;
    let (y, m): (i32, u32) = (c[1].parse().ok()?, c[2].parse().ok()?);
    (y > 1904 && (1..=12).contains(&m)).then_some(s)
}

/// The pixels could not be decoded.
struct Undecodable;

/// Hash of the decoded pixels as stored, ignoring every metadata tag.
fn pixel_digest(dir: &OwnedFd, name: &OsStr) -> Result<[u8; 32], Undecodable> {
    let fd = rustix::fs::openat(dir, name, rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC, rustix::fs::Mode::empty()).map_err(|_| Undecodable)?;
    if [".heic", ".heif", ".avif"].contains(&suffix(&name.to_string_lossy()).as_str()) {
        // The image crate has no HEIF decoder: heif-dec's PNG of it, as stored, is what is hashed.
        let png = std::env::temp_dir().join(format!(".pcmanfm-{}.png", hex(32)));
        let r = crate::api::thumb::heif_to_png(&fd, &png).map_err(|_| Undecodable).and_then(|_| {
            let f = std::fs::File::open(&png).map_err(|_| Undecodable)?;
            digest_of(std::io::BufReader::new(f))
        });
        let _ = std::fs::remove_file(&png);
        return r;
    }
    digest_of(std::io::BufReader::new(std::fs::File::from(fd)))
}

fn digest_of(src: impl std::io::BufRead + std::io::Seek) -> Result<[u8; 32], Undecodable> {
    use sha2::Digest as _;
    let reader = image::ImageReader::new(src).with_guessed_format().map_err(|_| Undecodable)?;
    let mut dec = reader.into_decoder().map_err(|_| Undecodable)?;
    use image::ImageDecoder;
    let _ = dec.orientation(); // never applied: the pixels as stored are what must not change
    let (w, h) = dec.dimensions();
    let ct = dec.color_type();
    // The header's claim is checked before the pixels are allocated, against the same budget as every other decode:
    // a 60000x60000 header asked for 14 GB here.
    let _room = crate::api::thumb::reserve_pixels(dec.total_bytes()).ok_or(Undecodable)?;
    let mut buf = vec![0u8; dec.total_bytes() as usize];
    dec.read_image(&mut buf).map_err(|_| Undecodable)?;
    let mut d = sha2::Sha256::new();
    d.update(format!("{ct:?}|{w}x{h}").as_bytes());
    d.update(&buf);
    Ok(d.finalize().into())
}

fn orientation(dir: &OwnedFd, name: &OsStr) -> ApiResult<i64> {
    let (_, out) = exiftool(&["-n".into(), "-s3".into(), "-IFD0:Orientation".into(), fd_path(dir, name)], dir, 60)?;
    let v = out.trim().parse::<i64>().unwrap_or(1);
    Ok(if turn_right(v).is_some() { v } else { 1 })
}

fn hex(n: usize) -> String {
    crate::api::media::hex(n)
}

/// edit_copy(): `edit(dir, src, tmp)` writes the changed copy beside the file, then it takes the file's mode (and
/// `mtime`) and replaces it. The original is untouched until the copy has checked out.
fn edit_copy(dir: &OwnedFd, name: &OsStr, mtime: Option<f64>, edit: impl FnOnce(&OsStr) -> ApiResult<()>) -> ApiResult<()> {
    let tmp = OsString::from(format!(".pcmanfm-{}{}", hex(32), suffix_raw(name)));
    let result = (|| -> ApiResult<()> {
        edit(&tmp)?;
        let st = fsops::lstat(dir, name)?;
        let fd = rustix::fs::openat(dir, &tmp, rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC, rustix::fs::Mode::empty())?;
        rustix::fs::fchmod(&fd, rustix::fs::Mode::from_raw_mode(st.st_mode & 0o7777))?;
        if let Some(t) = mtime {
            // The fraction can round up to a whole 1e9 ns, which futimens refuses (EINVAL): the edit then failed.
            let ts = rustix::fs::Timespec { tv_sec: t.floor() as i64, tv_nsec: (((t - t.floor()) * 1e9) as i64).clamp(0, 999_999_999) };
            rustix::fs::futimens(&fd, &rustix::fs::Timestamps { last_access: ts, last_modification: ts })?;
        }
        fsops::rename_replace(dir, &tmp, dir, name)?;
        Ok(())
    })();
    let _ = rustix::fs::unlinkat(dir, &tmp, rustix::fs::AtFlags::empty());
    result
}

/// The suffix as written (Path.suffix), for the temp copy: exiftool tells formats apart by it.
fn suffix_raw(name: &OsStr) -> String {
    let n = name.to_string_lossy();
    let lead = n.len() - n.trim_start_matches('.').len();
    match n[lead..].rfind('.') {
        Some(i) => n[lead + i..].to_string(),
        None => String::new(),
    }
}

fn mtime_of(dir: &OwnedFd, name: &OsStr) -> f64 {
    fsops::lstat(dir, name).map(|st| py_time(st.st_mtime, st.st_mtime_nsec as i64)).unwrap_or(0.0)
}

// ---------------------------------------------------------------- capture dates

fn cache_stem(folder: &Path) -> String {
    Sha1::digest(folder.to_string_lossy().as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// Files exiftool did not answer for (a timeout) are not asked again for a while: the answer on disk stays "unknown".
static UNANSWERED: LazyLock<Mutex<HashMap<(String, String, i128, u64), Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// {name: 'YYYY-MM-DDTHH:MM:SS'} for the photos and videos in `folder` that carry a capture date of their own; 501
/// without exiftool when some are not known yet.
pub(crate) fn folder_capture_dates(app: &App, g: &Guard, folder: &Path) -> ApiResult<HashMap<String, String>> {
    let dir = open_checked(g.folders, folder, Want::Dir)?;
    // name → (mtime_ns, size); links are not followed (a link's target may be outside the allowlist).
    let mut files: Vec<(String, (i128, u64))> = Vec::new();
    for name in fsops::names(&dir).unwrap_or_default() {
        let text = name.to_string_lossy().into_owned();
        if g.hidden_from_walk(&text) || !matches!(media_kind(&text), Some("image" | "video")) {
            continue;
        }
        let Ok(st) = fsops::lstat(&dir, &name) else { continue };
        if fsops::file_type(&st) == rustix::fs::FileType::RegularFile {
            files.push((text, (st.st_mtime as i128 * 1_000_000_000 + st.st_mtime_nsec as i128, st.st_size as u64)));
        }
        if files.len() >= *MAX_CAPTURE_FILES {
            break;
        }
    }
    let sig: HashMap<&str, (i128, u64)> = files.iter().map(|(n, s)| (n.as_str(), *s)).collect();
    let stem = cache_stem(folder);
    let cache_file = app.settings.state_dir.join("capture-dates").join(format!("{stem}.json"));
    let load = || -> HashMap<String, Option<String>> {
        let cache: Map<String, Value> = std::fs::read(&cache_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut out = HashMap::new();
        for (n, s) in &files {
            if let Some(Value::Array(row)) = cache.get(n) {
                let same = row.len() >= 3 && row[0].as_i64().map(|x| x as i128) == Some(s.0) && row[1].as_u64() == Some(s.1);
                if same {
                    out.insert(n.clone(), row[2].as_str().map(str::to_string));
                }
            }
        }
        out
    };
    let mut known = load();
    if files.iter().any(|(n, _)| !known.contains_key(n)) {
        if !have_exiftool() {
            return Err(ApiError::new(StatusCode::NOT_IMPLEMENTED, "this needs exiftool, which is not installed on this server"));
        }
        let _lock = FileLock::new(app, &format!("capture-{stem}"))?;
        known = load(); // another request may have done it while this one waited
        {
            let mut un = UNANSWERED.lock().unwrap();
            un.retain(|_, t| t.elapsed().as_secs_f64() <= *CAPTURE_RETRY_SECONDS);
        }
        let missing: Vec<String> = {
            let un = UNANSWERED.lock().unwrap();
            files.iter().filter(|(n, s)| !known.contains_key(n) && !un.contains_key(&(stem.clone(), n.clone(), s.0, s.1))).map(|(n, _)| n.clone()).collect()
        };
        let mut saved: Option<Instant> = None;
        for (ci, chunk) in missing.chunks(400).enumerate() {
            // QuickTimeUTC: video dates are stored in UTC and are turned into the server's local time, like the
            // wall-clock dates of photos.
            let mut args: Vec<OsString> = ["-json", "-fast2", "-api", "QuickTimeUTC=1", "-d", "%Y-%m-%dT%H:%M:%S", "-DateTimeOriginal", "-CreationDate", "-CreateDate"]
                .iter()
                .map(OsString::from)
                .collect();
            args.extend(chunk.iter().map(|n| fd_path(&dir, OsStr::new(n))));
            let (good, out) = exiftool(&args, &dir, 180)?;
            let rows: Vec<Value> = if good || !out.is_empty() { serde_json::from_str(if out.is_empty() { "[]" } else { &out }).unwrap_or_default() } else { Vec::new() };
            let mut answered = HashSet::new();
            let mut found = HashMap::new();
            for row in &rows {
                let src = row.get("SourceFile").and_then(Value::as_str).unwrap_or("");
                let name = src.rsplit('/').next().unwrap_or("").to_string();
                answered.insert(name.clone());
                let d = clean_date(row.get("DateTimeOriginal")).or_else(|| clean_date(row.get("CreationDate"))).or_else(|| clean_date(row.get("CreateDate")));
                found.insert(name, d);
            }
            // A file the tool never answered for is read again next time, not remembered as undated.
            for n in chunk {
                if answered.contains(n) {
                    known.insert(n.clone(), found.get(n).cloned().flatten());
                } else {
                    let s = sig[n.as_str()];
                    UNANSWERED.lock().unwrap().insert((stem.clone(), n.clone(), s.0, s.1), Instant::now());
                }
            }
            // The whole cache is rewritten, so on a big folder at most every few seconds, and at the end.
            let last = (ci + 1) * 400 >= missing.len();
            if !last && saved.is_some_and(|t| t.elapsed().as_secs_f64() < *CAPTURE_SAVE_SECONDS) {
                continue;
            }
            saved = Some(Instant::now());
            let mut doc = Map::new();
            for (n, s) in &files {
                if let Some(d) = known.get(n) {
                    doc.insert(n.clone(), json!([s.0 as i64, s.1, d]));
                }
            }
            let _ = (|| -> std::io::Result<()> {
                let parent = cache_file.parent().unwrap_or(Path::new("/"));
                std::fs::create_dir_all(parent)?;
                let tmp = parent.join(format!(".{stem}.json.{}.tmp", hex(32)));
                std::fs::write(&tmp, serde_json::to_vec(&Value::Object(doc))?)?;
                std::fs::rename(&tmp, &cache_file) // a cache that cannot be written only costs the next read
            })();
        }
    }
    Ok(known.into_iter().filter_map(|(n, d)| d.map(|d| (n, d))).collect())
}

enum Answer {
    Done(Response),
}

pub async fn capture_dates(State(app): State<Arc<App>>, req: Request) -> Response {
    let q: HashMap<String, String> = Query::<HashMap<String, String>>::try_from_uri(req.uri()).map(|q| q.0).unwrap_or_default();
    let a = app.clone();
    let r = blocking(move || {
        a.with_guard(|g| {
            let resolved = g.resolve(Some(q.get("path").map(String::as_str).unwrap_or("")), Perm::Read, false)?.path;
            if !resolved.is_dir() {
                return Err(ApiError::bad("not a folder"));
            }
            let dates = folder_capture_dates(&a, g, &resolved)?;
            Ok(Answer::Done(ok(json!({"path": resolved.to_string_lossy(), "dates": dates}))))
        })
    })
    .await;
    match r {
        Ok(Answer::Done(resp)) => resp,
        Err(e) => e.into_response(),
    }
}

/// The JSON body (as JsonBody reads it) and its bytes, kept for a hand-over.
async fn read_body(req: Request) -> (axum::http::request::Parts, Bytes, JsonBody) {
    let (parts, body) = req.into_parts();
    let ct = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
    let mime = ct.split(';').next().unwrap_or("").trim().to_string();
    let is_json = mime == "application/json" || (mime.starts_with("application/") && mime.ends_with("+json"));
    let bytes = axum::body::to_bytes(body, 64 * 1024 * 1024).await.unwrap_or_default();
    let jb = JsonBody(if is_json { serde_json::from_slice(&bytes).ok() } else { None });
    (parts, bytes, jb)
}

fn raw<'a>(body: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    match body.get(k) {
        None => Some(""),
        Some(v) => v.as_str(),
    }
}

fn offset_text(minutes: i64) -> String {
    let sign = if minutes < 0 { "-" } else { "+" };
    format!("{sign}{:02}:{:02}", minutes.abs() / 60, minutes.abs() % 60)
}

/// Write the capture date into the file's own metadata, at the UTC offset the caller states: the server's timezone is
/// not the photographer's.
pub async fn set_capture_date(State(app): State<Arc<App>>, req: Request) -> Response {
    let (_parts, _bytes, jb) = read_body(req).await;
    let a = app.clone();
    let r = blocking(move || {
        let body = jb.object()?;
        a.with_guard(|g| {
            let resolved = g.resolve(raw(&body, "path"), Perm::Write, false)?.path;
            if !resolved.is_file() {
                return Err(ApiError::bad("not a file"));
            }
            let name = name_text(&resolved);
            let kind = media_kind(&name);
            if !matches!(kind, Some("image" | "video")) {
                return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "only photos and videos have a capture date"));
            }
            let date = match body.get("date") {
                None => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
            };
            let Some(c) = ISO_DATE.captures(&date) else { return Err(ApiError::bad("date must look like 2024-05-01T14:22:10")) };
            let invalid = || ApiError::bad("invalid date or offset_minutes (whole minutes east of UTC, -720 to 840)");
            let n: Vec<u32> = (1..=6).map(|i| c[i].parse().unwrap_or(0)).collect();
            let naive = chrono::NaiveDate::from_ymd_opt(n[0] as i32, n[1], n[2])
                .filter(|_| n[0] >= 1)
                .and_then(|d| d.and_hms_opt(n[3], n[4], n[5]))
                .ok_or_else(invalid)?;
            let offset = match body.get("offset_minutes") {
                None | Some(Value::Null) => {
                    // A script calling by hand has no offset to give: the server's zone is the only guess.
                    use chrono::{Offset, TimeZone};
                    let local = chrono::Local.from_local_datetime(&naive).earliest().ok_or_else(invalid)?;
                    (local.offset().fix().local_minus_utc() as i64).div_euclid(60)
                }
                Some(Value::Number(x)) if x.is_i64() || x.is_u64() => x.as_i64().filter(|o| (-720..=840).contains(o)).ok_or_else(invalid)?,
                Some(_) => return Err(invalid()),
            };
            let epoch = (naive.and_utc().timestamp() - offset * 60) as f64;
            let stamp = date.replace('-', ":").replace('T', " ");
            let off = offset_text(offset);
            let parent = resolved.parent().unwrap_or(Path::new("/"));
            let dir = open_checked(g.folders, parent, Want::Dir)?;
            let fname = OsString::from(&name);
            let (args, before): (Vec<String>, Option<[u8; 32]>) = if kind == Some("video") {
                if !QUICKTIME_EXT.contains(&suffix(&name).as_str()) {
                    return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "a capture date can only be written into MOV and MP4 videos"));
                }
                (vec!["-api".into(), "QuickTimeUTC=1".into(), format!("-QuickTime:CreateDate={stamp}{off}"), format!("-QuickTime:ModifyDate={stamp}{off}"), format!("-Keys:CreationDate={stamp}{off}")], None)
            } else {
                let d = pixel_digest(&dir, &fname).map_err(|_| ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "this image could not be read, so it was left unchanged"))?;
                (vec![format!("-DateTimeOriginal={stamp}"), format!("-CreateDate={stamp}"), format!("-OffsetTimeOriginal={off}"), format!("-OffsetTimeDigitized={off}")], Some(d))
            };
            edit_copy(&dir, &fname, Some(epoch), |tmp| {
                let mut a: Vec<OsString> = vec!["-q".into(), "-o".into(), fd_path(&dir, tmp)];
                a.extend(args.iter().map(OsString::from));
                a.push(fd_path(&dir, &fname));
                let (good, _) = exiftool(&a, &dir, 300)?;
                if !good || !fsops::lexists(&dir, tmp) {
                    return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "the capture date could not be written into this file"));
                }
                if let Some(b) = before {
                    if pixel_digest(&dir, tmp).ok() != Some(b) {
                        return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "the edited copy did not check out; the file was left unchanged"));
                    }
                }
                Ok(())
            })?;
            Ok(Answer::Done(ok(json!({"status": "ok", "date": date, "offset_minutes": offset, "mtime": mtime_of(&dir, &fname)}))))
        })
    })
    .await;
    match r {
        Ok(Answer::Done(resp)) => resp,
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------- rotation

/// The rotation itself, for /api/rotate-image and the viewer page's buttons.
pub(crate) fn rotate_core(a: &App, g: &Guard, resolved: &Path, direction: &str) -> ApiResult<Value> {
    if direction != "left" && direction != "right" {
        return Err(ApiError::bad("direction must be left or right"));
    }
    if !resolved.is_file() {
        return Err(ApiError::bad("not a file"));
    }
    let name = name_text(resolved);
    let ext = suffix(&name);
    if PIXEL_ROTATE_EXT.contains(&ext.as_str()) {
        return rotate_pixels(a, g, resolved, &name, &ext, direction == "right");
    }
    if !TAG_ROTATE_EXT.contains(&ext.as_str()) {
        return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "this kind of image cannot be rotated here; it is left as it is"));
    }
    // One rotation of a file at a time, across both editions: a second click turns the first one's result.
    let lock_name: String = Sha1::digest(resolved.to_string_lossy().as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let _lock = FileLock::new(a, &format!("rotate-{lock_name}"))?;
    let dir = open_checked(g.folders, resolved.parent().unwrap_or(Path::new("/")), Want::Dir)?;
    let fname = OsString::from(&name);
    let before = pixel_digest(&dir, &fname).map_err(|_| ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "this image could not be read"))?;
    let now = orientation(&dir, &fname)?;
    let new = if direction == "right" { turn_right(now) } else { turn_left(now) }.unwrap_or(1);
    edit_copy(&dir, &fname, None, |tmp| {
        let (good, _) = exiftool(&["-n".into(), "-q".into(), "-o".into(), fd_path(&dir, tmp), format!("-IFD0:Orientation={new}").into(), fd_path(&dir, &fname)], &dir, 60)?;
        if !good || !fsops::lexists(&dir, tmp) {
            return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "the orientation of this image could not be written"));
        }
        if pixel_digest(&dir, tmp).ok() != Some(before) || orientation(&dir, tmp)? != new {
            return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "the rotated copy did not check out; the file was left unchanged"));
        }
        Ok(())
    })?;
    Ok(json!({"orientation": new, "mtime": mtime_of(&dir, &fname), "reencoded": false, "backup": null}))
}

/// PNG, WebP, HEIC: the pixels themselves turn. A re-encode keeps the original in the trash (a second name for the
/// same bytes), then the new file takes the name: it is never missing in between.
fn rotate_pixels(a: &App, g: &Guard, resolved: &Path, name: &str, ext: &str, right: bool) -> ApiResult<Value> {
    use crate::api::rotate_px;
    let lock_name: String = Sha1::digest(resolved.to_string_lossy().as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let _lock = FileLock::new(a, &format!("rotate-{lock_name}"))?;
    let dir = open_checked(g.folders, resolved.parent().unwrap_or(Path::new("/")), Want::Dir)?;
    let fname = OsString::from(name);
    let fd = open_checked(g.folders, resolved, Want::File)?;
    let spool = crate::api::docs::spool_dir(a)?;
    let (bytes, lossless) = match ext {
        ".png" => {
            let mut b = Vec::new();
            std::io::Read::read_to_end(&mut std::fs::File::from(fd.try_clone()?), &mut b)?;
            (rotate_px::rotate_png(&b, right)?, true)
        }
        ".webp" => {
            let mut b = Vec::new();
            std::io::Read::read_to_end(&mut std::fs::File::from(fd.try_clone()?), &mut b)?;
            rotate_px::rotate_webp(&b, right, &spool)?
        }
        _ => (rotate_px::rotate_heic(&fd, right, &spool)?, false),
    };
    let mut backup: Option<String> = None;
    edit_copy(&dir, &fname, None, |tmp| {
        fsops::atomic_write(dir.as_fd(), tmp, &bytes, 0o600)?;
        if !lossless {
            backup = Some(crate::api::trash::keep_in_trash(a, dir.as_fd(), &fname, resolved)?);
        }
        Ok(())
    })
    .inspect_err(|_| {
        if let Some(b) = &backup {
            crate::api::trash::drop_slot(a, b);
        }
    })?;
    Ok(json!({"orientation": 1, "mtime": mtime_of(&dir, &fname), "reencoded": !lossless, "backup": backup}))
}

pub async fn rotate_image(State(app): State<Arc<App>>, req: Request) -> Response {
    let (_parts, _bytes, jb) = read_body(req).await;
    let a = app.clone();
    let r = blocking(move || {
        let body = jb.object()?;
        a.with_guard(|g| {
            let resolved = g.resolve(raw(&body, "path"), Perm::Write, false)?.path;
            let direction = match body.get("direction") {
                None => "right".to_string(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => String::new(),
            };
            let mut v = rotate_core(&a, g, &resolved, &direction)?;
            v["status"] = json!("ok");
            Ok(Answer::Done(ok(v)))
        })
    })
    .await;
    match r {
        Ok(Answer::Done(resp)) => resp,
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------- rename by date

fn rename_log_dir(app: &App) -> PathBuf {
    app.settings.state_dir.join("rename-log")
}

/// Undoable bulk renames, newest first; expired ones and those past the newest 50 are dropped.
fn rename_batches(app: &App) -> Vec<Map<String, Value>> {
    let cutoff = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0) - app.settings.trash_days * 86400.0;
    let mut files: Vec<PathBuf> = std::fs::read_dir(rename_log_dir(app))
        .map(|r| r.flatten().map(|e| e.path()).filter(|p| p.extension() == Some(OsStr::new("json"))).collect())
        .unwrap_or_default();
    files.sort();
    files.reverse();
    let mut out = Vec::new();
    for (n, f) in files.iter().enumerate() {
        let Some(Value::Object(data)) = std::fs::read(f).ok().and_then(|b| serde_json::from_slice(&b).ok()) else { continue };
        if data.get("at").and_then(Value::as_f64).unwrap_or(0.0) < cutoff || n >= RENAME_LOG_KEEP {
            let _ = std::fs::remove_file(f);
            continue;
        }
        out.push(data);
    }
    out
}

fn date_name(name: &str, date: &str) -> String {
    format!("{}--{}", &date[..10], DATE_PREFIX.replace(name, ""))
}

/// None when `src` may be renamed to `target` (same folder), else the reason.
fn can_rename(g: &Guard, src: &Path, target: &Path) -> Option<String> {
    if g.denied_name(&name_text(target)) || g.denied_name(&name_text(src)) {
        return Some("blocked by the denylist".into());
    }
    if !g.path_allowed(src.parent().unwrap_or(Path::new("/")), Perm::Write) || !g.folders.match_entry(target).is_some_and(|e| e.write) {
        return Some("write is not permitted here".into());
    }
    if exists(target) {
        return Some(format!("'{}' already exists", name_text(target)));
    }
    None
}

/// The video half of a Live Photo, or None.
fn live_photo_video(path: &Path) -> Option<PathBuf> {
    let name = name_text(path);
    if !LIVE_STILL_EXT.contains(&suffix(&name).as_str()) {
        return None;
    }
    let stem = stem_of(&name).to_lowercase();
    for e in std::fs::read_dir(path.parent()?).ok()?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if suffix(&n) == ".mov" && stem_of(&n).to_lowercase() == stem && e.path().is_file() && std::fs::metadata(e.path()).is_ok_and(|m| m.len() <= *LIVE_VIDEO_MAX_BYTES) {
            return Some(e.path());
        }
    }
    None
}

/// A rename that never replaces; Err(target) when the name was taken meanwhile.
fn rename_noreplace(g: &Guard, a: &Path, b: &Path) -> Result<(), Result<PathBuf, ApiError>> {
    let dir = open_checked(g.folders, a.parent().unwrap_or(Path::new("/")), Want::Dir).map_err(Err)?;
    match fsops::rename_noreplace(&dir, a.file_name().unwrap_or_default(), &dir, b.file_name().unwrap_or_default()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(Ok(b.to_path_buf())),
        Err(e) => Err(Err(e.into())),
    }
}

fn batch_id() -> String {
    format!("{}-{}", chrono::Local::now().format("%Y%m%d%H%M%S"), hex(8))
}

fn now_f64() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn write_log(app: &App, id: &str, doc: &Value) -> std::io::Result<()> {
    let d = rename_log_dir(app);
    std::fs::create_dir_all(&d)?;
    let tmp = d.join(format!(".{id}.{}.tmp", hex(32)));
    std::fs::write(&tmp, py_dumps(doc))?;
    std::fs::rename(&tmp, d.join(format!("{id}.json")))
}

/// Propose (and with apply, perform) 'YYYY-MM-DD--<name>' from the date each file was taken. Only a date stored in
/// the file counts: the filesystem's is often just when the file was copied here.
pub async fn rename_by_date(State(app): State<Arc<App>>, req: Request) -> Response {
    let (_parts, _bytes, jb) = read_body(req).await;
    let a = app.clone();
    let r = blocking(move || {
        let body = jb.object()?;
        let apply = body.get("apply") == Some(&Value::Bool(true));
        let paths = match body.get("paths") {
            Some(Value::Array(p)) if !p.is_empty() && p.len() <= *MAX_RENAME_BY_DATE => p.clone(),
            _ => return Err(ApiError::bad(format!("paths must list 1 to {} files", *MAX_RENAME_BY_DATE))),
        };
        a.with_guard(|g| {
            let mut items: Vec<Map<String, Value>> = Vec::new();
            let mut pairs: Vec<Value> = Vec::new();
            let mut dates: HashMap<PathBuf, HashMap<String, String>> = HashMap::new();
            let result = (|| -> ApiResult<()> {
                for raw_path in &paths {
                    let resolved = g.resolve(raw_path.as_str(), Perm::Read, true)?.path;
                    let name = name_text(&resolved);
                    let mut item = Map::new();
                    for (k, v) in [("path", json!(resolved.to_string_lossy())), ("name", json!(name)), ("new_name", Value::Null), ("capture_time", Value::Null), ("status", json!("skipped")), ("reason", Value::Null)] {
                        item.insert(k.into(), v);
                    }
                    let lst = std::fs::symlink_metadata(&resolved);
                    let reason: Option<String> = if !exists(&resolved) {
                        Some("not found".into())
                    } else if lst.as_ref().is_ok_and(|m| m.file_type().is_symlink()) || !resolved.is_file() {
                        Some("not a file".into())
                    } else if !matches!(media_kind(&name), Some("image" | "video")) {
                        Some("not a photo or video".into())
                    } else {
                        None
                    };
                    if let Some(r) = reason {
                        item.insert("reason".into(), json!(r));
                        items.push(item);
                        continue;
                    }
                    let parent = resolved.parent().unwrap_or(Path::new("/")).to_path_buf();
                    if !dates.contains_key(&parent) {
                        let d = folder_capture_dates(&a, g, &parent)?;
                        dates.insert(parent.clone(), d);
                    }
                    let Some(date) = dates[&parent].get(&name).cloned() else {
                        item.insert("reason".into(), json!("no capture date in the file"));
                        items.push(item);
                        continue;
                    };
                    let new_name = date_name(&name, &date);
                    item.insert("capture_time".into(), json!(date));
                    item.insert("new_name".into(), json!(new_name));
                    let target = parent.join(&new_name);
                    if target == resolved {
                        item.insert("status".into(), json!("already"));
                        items.push(item);
                        continue;
                    }
                    let mut moves = vec![(resolved.clone(), target.clone())];
                    if let Some(video) = live_photo_video(&resolved) {
                        // The two halves of a Live Photo stay a pair.
                        let vname = name_text(&video);
                        moves.push((video.clone(), parent.join(format!("{}{}", stem_of(&new_name), suffix_raw(OsStr::new(&vname))))));
                    }
                    if let Some(r) = moves.iter().find_map(|(x, y)| can_rename(g, x, y)) {
                        item.insert("reason".into(), json!(r));
                        items.push(item);
                        continue;
                    }
                    item.insert("status".into(), json!("ready"));
                    if apply {
                        let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
                        let mut clash = None;
                        for (x, y) in &moves {
                            match rename_noreplace(g, x, y) {
                                Ok(()) => done.push((x.clone(), y.clone())),
                                Err(Ok(taken)) => {
                                    clash = Some(taken);
                                    break;
                                }
                                Err(Err(e)) => {
                                    pairs.extend(done.iter().map(|(x, y)| json!([x.to_string_lossy(), y.to_string_lossy()])));
                                    items.push(item);
                                    return Err(e);
                                }
                            }
                        }
                        if let Some(taken) = clash {
                            for (x, y) in done.iter().rev() {
                                // A Live Photo is renamed whole or not at all.
                                let _ = std::fs::rename(y, x);
                            }
                            item.insert("status".into(), json!("skipped"));
                            item.insert("reason".into(), json!(format!("'{}' already exists", name_text(&taken))));
                            items.push(item);
                            continue;
                        }
                        pairs.extend(done.iter().map(|(x, y)| json!([x.to_string_lossy(), y.to_string_lossy()])));
                        item.insert("status".into(), json!("renamed"));
                    }
                    items.push(item);
                }
                Ok(())
            })();
            // Written even when a rename fails half way: what was renamed can still be put back.
            let mut batch = Value::Null;
            if !pairs.is_empty() {
                let id = batch_id();
                if write_log(&a, &id, &json!({"id": id, "at": now_f64(), "pairs": pairs})).is_ok() {
                    batch = json!(id);
                }
            }
            result?;
            let renamed = items.iter().filter(|i| i.get("status") == Some(&json!("renamed"))).count();
            Ok(Answer::Done(ok(json!({"items": items, "renamed": renamed, "applied": apply, "batch": batch}))))
        })
    })
    .await;
    match r {
        Ok(Answer::Done(resp)) => resp,
        Err(e) => e.into_response(),
    }
}

pub async fn batches(State(app): State<Arc<App>>) -> ApiResult<Response> {
    blocking(move || {
        let out: Vec<Value> = rename_batches(&app)
            .iter()
            .filter_map(|b| {
                let pairs = b.get("pairs").and_then(Value::as_array).filter(|p| !p.is_empty())?;
                let first = pairs[0].get(0).and_then(Value::as_str).unwrap_or("");
                let folder = Path::new(first).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                Some(json!({"id": b.get("id"), "at": b.get("at"), "count": pairs.len(), "folder": folder}))
            })
            .collect();
        Ok(ok(json!({"batches": out})))
    })
    .await
}

/// Put a bulk rename back. Every move is checked again from scratch: files may have been renamed again, deleted, or
/// their folder made read-only since.
pub async fn rename_undo(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    blocking(move || {
        let body = body.object()?;
        let bid = match body.get("id") {
            None => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
        };
        let apply = body.get("apply") == Some(&Value::Bool(true));
        if !BATCH_ID.is_match(&bid) {
            return Err(ApiError::bad("invalid batch id"));
        }
        let Some(batch) = rename_batches(&app).into_iter().find(|b| b.get("id").and_then(Value::as_str) == Some(bid.as_str())) else {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "this rename can no longer be undone"));
        };
        app.with_guard(|g| {
            let mut items = Vec::new();
            let mut left: Vec<Value> = Vec::new();
            let mut restored = 0;
            for pair in batch.get("pairs").and_then(Value::as_array).cloned().unwrap_or_default() {
                let old = pair.get(0).and_then(Value::as_str).unwrap_or("").to_string();
                let new = pair.get(1).and_then(Value::as_str).unwrap_or("").to_string();
                let base = |p: &str| p.rsplit('/').next().unwrap_or("").to_string();
                let mut item = Map::new();
                for (k, v) in [("name", json!(base(&new))), ("new_name", json!(base(&old))), ("status", json!("skipped")), ("reason", Value::Null)] {
                    item.insert(k.into(), v);
                }
                let resolved = g.resolve(Some(&new), Perm::Write, true).and_then(|s| Ok((s.path, g.resolve(Some(&old), Perm::Write, true)?.path)));
                let (src, dst) = match resolved {
                    Ok(x) => x,
                    Err(e) => {
                        item.insert("reason".into(), json!(e.message));
                        left.push(json!([old, new]));
                        items.push(Value::Object(item));
                        continue;
                    }
                };
                let reason = if !exists(&src) {
                    Some("no longer there".to_string())
                } else if src.parent() != dst.parent() {
                    Some("moved since".to_string())
                } else {
                    can_rename(g, &src, &dst)
                };
                if let Some(r) = reason {
                    item.insert("reason".into(), json!(r));
                    left.push(json!([old, new]));
                    items.push(Value::Object(item));
                    continue;
                }
                item.insert("status".into(), json!("ready"));
                if apply {
                    match rename_noreplace(g, &src, &dst) {
                        Ok(()) => {
                            item.insert("status".into(), json!("restored"));
                            restored += 1;
                        }
                        Err(Ok(_)) => {
                            item.insert("status".into(), json!("skipped"));
                            item.insert("reason".into(), json!(format!("'{}' already exists", name_text(&dst))));
                            left.push(json!([old, new]));
                        }
                        Err(Err(e)) => return Err(e),
                    }
                }
                items.push(Value::Object(item));
            }
            if apply {
                if left.is_empty() {
                    let _ = std::fs::remove_file(rename_log_dir(&app).join(format!("{bid}.json"))); // fully undone: never offered twice
                } else {
                    let mut b = batch.clone();
                    b.insert("pairs".into(), Value::Array(left));
                    write_log(&app, &bid, &Value::Object(b))?;
                }
            }
            Ok(ok(json!({"items": items, "restored": restored, "applied": apply})))
        })
    })
    .await
}
