//! Folder listing and file download: `/api/list`, `/api/raw`, `/api/disk`.
//!
//! Both open what they serve through `open_checked()`: a folder is listed from its own descriptor (entries are
//! stat'ed relative to it), and a file is streamed from the descriptor that was checked, never by its path again.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use rustix::fs::{AtFlags, FileType, Stat};
use serde_json::{json, Value};

use crate::api::{ok, py_json_bytes};
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::security::names::{media_kind, splitext};
use crate::security::paths::{open_checked, Guard, Want};

type Params = Query<HashMap<String, String>>;

const LIVE_STILL_EXT: &[&str] = &[".jpg", ".jpeg", ".heic", ".heif"];
const HEIC_EXT: &[&str] = &[".heic", ".heif"];

/// st_mtime as Python computes it (seconds + nanoseconds * 1e-9, as a double).
pub fn py_time(sec: i64, nsec: i64) -> f64 {
    sec as f64 + nsec as f64 * 1e-9
}

pub fn mtime(st: &Stat) -> f64 {
    py_time(st.st_mtime as i64, st.st_mtime_nsec as i64)
}

pub fn ctime(st: &Stat) -> f64 {
    py_time(st.st_ctime as i64, st.st_ctime_nsec as i64)
}

/// repr(float): the shortest text that reads back the same; integral values keep their ".0".
pub fn py_float(f: f64) -> String {
    let s = format!("{f}");
    if s.contains(['.', 'e', 'i', 'N']) { s } else { format!("{s}.0") }
}

fn is_dir(st: &Stat) -> bool {
    FileType::from_raw_mode(st.st_mode as _) == FileType::Directory
}

struct Item {
    name: String,
    /// The name as the folder holds it: a name that is not UTF-8 is still stat'ed by its own bytes.
    raw: Vec<u8>,
    /// lstat() unless the entry is a link, then stat() of what it points at (None: broken).
    link: bool,
    follow: Option<Stat>,
}

impl Item {
    fn is_dir(&self) -> bool {
        self.follow.as_ref().is_some_and(is_dir)
    }
}

/// One row of a listing, as the Python edition's entry_info() builds it.
fn entry_info(guard: &Guard, dir: &OwnedFd, folder: &Path, it: &Item) -> ApiResult<Value> {
    let path = folder.join(OsStr::from_bytes(&it.raw));
    let mut outside = false;
    let mut broken = false;
    let st = if it.link && crate::security::paths::realpath(&path).is_ok_and(|r| !guard.path_allowed(&r, Perm::Read)) {
        // Describe the link itself: its target's size and dates are not ours to show.
        outside = true;
        rustix::fs::statat(dir, it.raw.as_slice(), AtFlags::SYMLINK_NOFOLLOW)?
    } else {
        match &it.follow {
            Some(st) => *st,
            None => {
                broken = true;
                rustix::fs::statat(dir, it.raw.as_slice(), AtFlags::SYMLINK_NOFOLLOW)?
            }
        }
    };
    let d = is_dir(&st);
    Ok(json!({"name": it.name, "path": path.to_string_lossy(), "is_dir": d, "size": st.st_size, "mtime": mtime(&st),
              "ctime": ctime(&st), "is_link": it.link, "broken": broken, "outside": outside,
              "media": if d { None } else { media_kind(&it.name) }}))
}

/// {still: video} for each photo with a short same-stem .mov beside it (an iPhone Live Photo), as in Python.
fn live_photo_videos(names: &[&str], sizes: &HashMap<&str, i64>, max: u64) -> HashMap<String, String> {
    let mut movs: HashMap<String, &str> = HashMap::new();
    for n in names {
        let (stem, ext) = splitext(n);
        if ext.to_lowercase() == ".mov" && sizes.get(n).is_some_and(|s| *s <= max as i64) {
            movs.entry(stem.to_lowercase()).or_insert(n);
        }
    }
    let mut out = HashMap::new();
    let mut used = HashSet::new();
    for n in names {
        let (stem, ext) = splitext(n);
        let stem = stem.to_lowercase();
        if LIVE_STILL_EXT.contains(&ext.to_lowercase().as_str()) && !used.contains(&stem) {
            if let Some(m) = movs.get(&stem) {
                out.insert(n.to_string(), m.to_string());
                used.insert(stem); // IMG_1.JPG and IMG_1.HEIC cannot both own IMG_1.MOV
            }
        }
    }
    out
}

pub async fn list(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    let app2 = app.clone();
    let (body, total, truncated) = blocking(move || {
        app2.with_guard(|g| {
            let r = g.resolve(q.get("path").map(String::as_str), Perm::Read, false)?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_dir()) {
                return Err(ApiError::bad("not a folder"));
            }
            let type_filter = q.get("type").map(|t| t.to_lowercase().trim_start_matches('.').to_string()).unwrap_or_default();
            let sort = q.get("sort").map(String::as_str).unwrap_or("name");
            let desc = q.get("desc").map(String::as_str) == Some("1");
            let max = app2.settings.max_list_entries;

            let dir = open_checked(g.folders, &r.path, Want::Dir)?;
            // R148: a save, copy, move or rotate cut off by a crash leaves its `.pcmanfm-*` temporary file beside the
            // target; a day on nothing can still be writing it, so a listing of a folder we may write removes it.
            let sweep_before = g.path_allowed(&r.path, Perm::Write)
                .then(|| SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0) - 86400.0);
            let mut items = Vec::new();
            let mut reader = rustix::fs::Dir::read_from(&dir)?;
            while let Some(de) = reader.read() {
                let de = de?;
                let raw = de.file_name().to_bytes();
                if raw == b"." || raw == b".." {
                    continue;
                }
                let name = String::from_utf8_lossy(raw).into_owned();
                if g.hidden_from_walk(&name) {
                    continue;
                }
                let link = match de.file_type() {
                    FileType::Unknown => rustix::fs::statat(&dir, raw, AtFlags::SYMLINK_NOFOLLOW)
                        .is_ok_and(|s| FileType::from_raw_mode(s.st_mode as _) == FileType::Symlink),
                    t => t == FileType::Symlink,
                };
                let follow = rustix::fs::statat(&dir, raw, AtFlags::empty()).ok();
                if let (Some(cutoff), Some(st)) = (sweep_before, follow.as_ref()) {
                    let file = !link && FileType::from_raw_mode(st.st_mode as _) == FileType::RegularFile;
                    if file && raw.starts_with(b".pcmanfm-") && mtime(st) < cutoff && rustix::fs::unlinkat(&dir, raw, AtFlags::empty()).is_ok() {
                        continue;
                    }
                }
                items.push(Item { name, raw: raw.to_vec(), link, follow });
            }
            items.sort_by_cached_key(|it| it.name.to_lowercase());

            // A Live Photo is one tile: its video is listed only when asked for by type.
            // Only a regular file is a Live Photo's video: a folder named "IMG_1.mov" was hidden from the listing.
            let sizes: HashMap<&str, i64> = items
                .iter()
                .filter(|it| it.name.to_lowercase().ends_with(".mov") && it.follow.as_ref().is_some_and(|s| FileType::from_raw_mode(s.st_mode as _) == FileType::RegularFile))
                .map(|it| (it.name.as_str(), it.follow.as_ref().map(|s| s.st_size as i64).unwrap_or(0)))
                .collect();
            let names: Vec<&str> = items.iter().map(|it| it.name.as_str()).collect();
            let live = if type_filter != "mov" {
                live_photo_videos(&names, &sizes, app2.settings.live_video_max_bytes)
            } else {
                HashMap::new()
            };
            let paired: HashSet<&String> = live.values().collect();
            let mut items: Vec<Item> = items.into_iter().filter(|it| !paired.contains(&it.name)).collect();
            if !type_filter.is_empty() {
                items.retain(|it| {
                    it.is_dir() || splitext(&it.name).1.to_lowercase().trim_start_matches('.') == type_filter
                });
            }
            let total = items.len();
            if total > max {
                // Folders stay; the files that fit are the first in the order asked for.
                let (dirs, mut files): (Vec<Item>, Vec<Item>) = items.into_iter().partition(Item::is_dir);
                let key = |it: &Item| -> Option<f64> {
                    let st = it.follow.as_ref()?;
                    Some(match sort {
                        "mtime" => mtime(st),
                        "ctime" => ctime(st),
                        _ => st.st_size as f64,
                    })
                };
                if matches!(sort, "mtime" | "ctime" | "size") {
                    // Python's sort gives up (leaving name order) when one entry cannot be stat'ed.
                    if files.iter().all(|f| key(f).is_some()) {
                        files.sort_by(|a, b| {
                            let o = key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal);
                            if desc { o.reverse() } else { o }
                        });
                    }
                } else if desc {
                    files.sort_by_cached_key(|f| std::cmp::Reverse(f.name.to_lowercase()));
                }
                let mut dirs = dirs;
                dirs.truncate(max);
                files.truncate(max.saturating_sub(dirs.len()));
                items = dirs;
                items.extend(files);
            }
            let mut out = Vec::with_capacity(items.len());
            for it in &items {
                // An entry removed while the folder was read (a build, a sync) is left out: it failed the whole
                // listing with a 500 before.
                let mut info = match entry_info(g, &dir, &r.path, it) {
                    Ok(v) => v,
                    Err(e) if e.status == StatusCode::NOT_FOUND => continue,
                    Err(e) => return Err(e),
                };
                if let Some(v) = live.get(&it.name) {
                    if info["is_dir"] == false {
                        info["live_photo"] = json!(v);
                    }
                }
                out.push(info);
            }
            Ok((py_json_bytes(&Value::Array(out)), total, total > max))
        })
    })
    .await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/json".to_string()),
            (header::HeaderName::from_static("x-total-entries"), total.to_string()),
            (header::HeaderName::from_static("x-truncated"), if truncated { "1" } else { "0" }.to_string()),
        ],
        body,
    )
        .into_response())
}

pub async fn disk(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    blocking(move || {
        let path = app.with_guard(|g| g.resolve(q.get("path").map(String::as_str), Perm::Read, false))?.path;
        let s = rustix::fs::statvfs(&path)?;
        let f = s.f_frsize;
        // shutil.disk_usage(): free is what an ordinary user may still write.
        Ok(ok(json!({"total": s.f_blocks * f, "free": s.f_bavail * f, "used": (s.f_blocks - s.f_bfree) * f})))
    })
    .await
}

// ------------------------------------------------------------------------------------------------- raw download

/// mimetypes.guess_type(), with /etc/mime.types laid over Python's own table as Python does.
static MIME: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    let mut map: HashMap<String, String> =
        crate::mime_table::TYPES.iter().map(|(e, t)| (e.to_string(), t.to_string())).collect();
    if let Ok(text) = std::fs::read_to_string("/etc/mime.types") {
        for line in text.lines() {
            let words: Vec<&str> = line.split_whitespace().take_while(|w| !w.starts_with('#')).collect();
            if let Some((t, exts)) = words.split_first() {
                for e in exts {
                    map.insert(format!(".{e}"), t.to_string());
                }
            }
        }
    }
    map
});

pub fn guess_type(name: &str) -> Option<String> {
    let mut name = name.to_string();
    loop {
        let (base, ext) = splitext(&name);
        let ext = ext.to_lowercase(); // once, not once per entry of the table
        match crate::mime_table::SUFFIXES.iter().find(|(s, _)| *s == ext) {
            Some((_, to)) => name = format!("{base}{to}"),
            None => break,
        }
    }
    let (mut base, mut ext) = splitext(&name);
    if crate::mime_table::ENCODINGS.contains(&ext) {
        (base, ext) = splitext(base);
    }
    let _ = base;
    MIME.get(&ext.to_lowercase()).cloned()
}

/// werkzeug's get_content_type(): text, XML and script types say they are UTF-8.
fn content_type(mime: &str) -> String {
    const CHARSET: &[&str] = &["application/ecmascript", "application/javascript", "application/sql", "application/xml",
                               "application/xml-dtd", "application/xml-external-parsed-entity"];
    if mime.starts_with("text/") || CHARSET.contains(&mime) || mime.ends_with("+xml") {
        format!("{mime}; charset=utf-8")
    } else {
        mime.to_string()
    }
}

const TOKEN_CHARS: &str = "!#$%&'*+-.0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ^_`abcdefghijklmnopqrstuvwxyz|~";

fn quote_header_value(v: &str) -> String {
    if !v.is_empty() && v.chars().all(|c| TOKEN_CHARS.contains(c)) {
        return v.to_string();
    }
    format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
}

/// werkzeug's send_file(download_name=...): an ASCII name as it is, any other also as an RFC 5987 `filename*`.
pub fn content_disposition(name: &str, attachment: bool) -> String {
    let kind = if attachment { "attachment" } else { "inline" };
    if name.is_ascii() {
        return format!("{kind}; filename={}", quote_header_value(name));
    }
    use unicode_normalization::UnicodeNormalization;
    let simple: String = name.nfkd().filter(char::is_ascii).collect();
    const KEEP: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'!').remove(b'#').remove(b'$').remove(b'&').remove(b'+').remove(b'-').remove(b'.')
        .remove(b'^').remove(b'_').remove(b'`').remove(b'|').remove(b'~');
    let quoted = percent_encoding::utf8_percent_encode(name, KEEP);
    format!("{kind}; filename={}; filename*=UTF-8''{quoted}", quote_header_value(&simple))
}

/// werkzeug's parse_range_header() then range_for_length(): one satisfiable byte range, or why not.
enum Ranged {
    Part(u64, u64),
    Unsatisfiable,
}

fn plain_int(s: &str) -> Option<i64> {
    let s = s.trim_matches([' ', '\t']);
    let digits = s.strip_prefix('-').unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn parse_range(value: &str, length: u64) -> Ranged {
    let Some((units, rng)) = value.split_once('=') else { return Ranged::Unsatisfiable };
    let mut ranges: Vec<(i64, Option<i64>)> = Vec::new();
    let mut last_end: i64 = 0;
    for item in rng.split(',') {
        let item = item.trim_matches([' ', '\t']);
        if !item.contains('-') {
            return Ranged::Unsatisfiable;
        }
        if item.starts_with('-') {
            if last_end < 0 {
                return Ranged::Unsatisfiable;
            }
            match plain_int(item) {
                Some(0) | None => return Ranged::Unsatisfiable,
                Some(b) => ranges.push((b, None)),
            }
            last_end = -1;
        } else {
            let (b, e) = item.split_once('-').unwrap();
            let Some(begin) = plain_int(b) else { return Ranged::Unsatisfiable };
            if begin < last_end || last_end < 0 {
                return Ranged::Unsatisfiable;
            }
            let e = e.trim_matches([' ', '\t']);
            let end = if e.is_empty() {
                None
            } else {
                match plain_int(e) {
                    Some(v) if begin < v + 1 => Some(v + 1),
                    _ => return Ranged::Unsatisfiable,
                }
            };
            last_end = end.unwrap_or(-1);
            ranges.push((begin, end));
        }
    }
    let len = length as i64;
    if units.trim_matches([' ', '\t']).to_lowercase() != "bytes" || ranges.len() != 1 {
        return Ranged::Unsatisfiable;
    }
    let (mut start, end) = ranges[0];
    let end = match end {
        Some(e) => e,
        None => {
            if start < 0 {
                start += len;
            }
            len
        }
    };
    if start < 0 || start >= end || start >= len {
        return Ranged::Unsatisfiable;
    }
    Ranged::Part(start as u64, end.min(len) as u64)
}

/// httpdate panics on a time before 1970 (and past 9999): such a Last-Modified is sent as the epoch instead.
fn http_date(t: SystemTime) -> String {
    let t = t.max(UNIX_EPOCH).min(UNIX_EPOCH + Duration::from_secs(253_402_300_799));
    httpdate::fmt_http_date(t)
}

/// Compiled once: it was compiled on every call, up to three times for one conditional download.
static ETAG_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#"([Ww]/)?(?:"(.*?)"|(.*?))(?:\s*,\s*|$)"#).unwrap());

/// werkzeug's parse_etags(): the tags a conditional header names ("*" for any).
fn parse_etags(v: Option<&str>) -> Option<(HashSet<String>, HashSet<String>, bool)> {
    let v = v?.trim();
    if v.is_empty() {
        return None;
    }
    let (mut strong, mut weak, mut star) = (HashSet::new(), HashSet::new(), false);
    let re = &*ETAG_RE;
    let mut pos = 0;
    while pos < v.len() {
        let Some(c) = re.captures_at(v, pos) else { break };
        let whole = c.get(0).unwrap();
        if whole.end() == pos {
            break;
        }
        pos = whole.end();
        let is_weak = c.get(1).is_some();
        let raw = c.get(2).or(c.get(3)).map(|m| m.as_str()).unwrap_or("");
        if raw == "*" {
            star = true;
            break;
        }
        if is_weak { weak.insert(raw.to_string()) } else { strong.insert(raw.to_string()) };
    }
    Some((strong, weak, star))
}

/// werkzeug's is_resource_modified() for If-None-Match, If-Match and If-Modified-Since.
fn resource_modified(h: &HeaderMap, etag: &str, last_modified: SystemTime, if_range: bool) -> bool {
    let get = |n: &str| h.get(n).and_then(|v| v.to_str().ok());
    let lm_secs = last_modified.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut unmodified = false;
    let since = if if_range { get("if-range") } else { get("if-modified-since") };
    let if_range_tag = if_range.then(|| get("if-range")).flatten().filter(|v| httpdate::parse_http_date(v).is_err());
    if let Some(Ok(since)) = since.map(httpdate::parse_http_date) {
        let since = since.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        unmodified = lm_secs <= since;
    }
    if let Some(tag) = if_range_tag {
        let tag = tag.trim().trim_start_matches("W/").trim_matches('"');
        return tag != etag;
    }
    if let Some((strong, weak, star)) = parse_etags(get("if-none-match")) {
        unmodified = star || strong.contains(etag) || weak.contains(etag);
    }
    if let Some((strong, _, star)) = parse_etags(get("if-match")) {
        unmodified = !(star || strong.contains(etag));
    }
    !unmodified
}

/// What a browser may render from this origin without a sandbox: nothing that can run script.
fn passive(mime: &str) -> bool {
    mime == "application/pdf"
        || mime == "text/plain"
        || (matches!(mime.split('/').next(), Some("image" | "audio" | "video")) && mime != "image/svg+xml")
}

pub struct Opened {
    file: std::fs::File,
    size: u64,
    mtime: f64,
    modified: SystemTime,
    path: PathBuf,
    mime: String,
}

pub async fn raw(
    State(app): State<Arc<App>>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    req: axum::extract::Request,
) -> ApiResult<Response> {
    let q: HashMap<String, String> = Query::<HashMap<String, String>>::try_from_uri(req.uri()).map(|q| q.0).unwrap_or_default();
    let headers = req.headers().clone();
    let download = q.get("download").map(String::as_str) == Some("1");
    let name = q.get("path").map(|p| p.rsplit('/').next().unwrap_or("").to_string()).unwrap_or_default();
    let suffix = splitext(&name).1.to_lowercase();
    let _ = (&peer, &suffix);
    enum Raw {
        File(Opened),
        Converting,
    }
    let opened = blocking(move || {
        app.with_guard(|g| {
            let r = g.resolve(q.get("path").map(String::as_str), Perm::Read, false)?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_file()) {
                return Err(ApiError::bad("not a file"));
            }
            g.block_if_secret(&r.path, "raw access and download")?;
            let name = r.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let suffix = splitext(&name).1.to_lowercase();
            let fd = open_checked(g.folders, &r.path, Want::File)?;
            if !download {
                // Viewing gets a converted stand-in for the two kinds no mainstream browser decodes itself.
                use crate::api::viewing;
                let v = crate::api::media::Version::of(&r.path, &fd)?;
                if HEIC_EXT.contains(&suffix.as_str()) {
                    let out = viewing::heic_as_jpeg(&app, &v, &fd)?;
                    return Ok(Raw::File(Opened::new(std::fs::File::open(&out)?.into(), out, "image/jpeg".into())?));
                }
                if media_kind(&name) == Some("video") && viewing::needs_transcode(&v, &suffix, &fd) {
                    return Ok(match viewing::video_state(&app, &v, &fd)? {
                        viewing::VideoState::Ready(out) => Raw::File(Opened::new(std::fs::File::open(&out)?.into(), out, "video/mp4".into())?),
                        // Converting takes minutes on a Pi: answer at once and let the page ask again.
                        viewing::VideoState::Converting => Raw::Converting,
                    });
                }
            }
            let mime = guess_type(&name).unwrap_or_else(|| "application/octet-stream".into());
            Ok(Raw::File(Opened::new(fd, r.path, mime)?))
        })
    })
    .await?;
    let opened = match opened {
        Raw::File(o) => o,
        Raw::Converting => {
            let mut r = crate::api::ok(serde_json::json!({"status": "converting"}));
            *r.status_mut() = StatusCode::ACCEPTED;
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("3"));
            return Ok(r);
        }
    };
    let csp = !passive(&opened.mime);
    send_file(opened, &headers, download, 0, csp).await
}

/// A file time as a SystemTime. A time before 1970 (an upload stamped with a negative lastModified, an old archive)
/// was cast to u64, a time far past the end of SystemTime, and the add panicked: every download of the file failed.
pub fn system_time(sec: i64, nsec: i64) -> SystemTime {
    let nsec = nsec.clamp(0, 999_999_999) as u32;
    if sec >= 0 {
        UNIX_EPOCH.checked_add(Duration::new(sec as u64, nsec)).unwrap_or(UNIX_EPOCH)
    } else {
        UNIX_EPOCH.checked_sub(Duration::new(sec.unsigned_abs(), 0)).and_then(|t| t.checked_add(Duration::new(0, nsec))).unwrap_or(UNIX_EPOCH)
    }
}

impl Opened {
    pub fn new(fd: OwnedFd, path: PathBuf, mime: String) -> ApiResult<Opened> {
        let st = rustix::fs::fstat(&fd)?;
        if FileType::from_raw_mode(st.st_mode as _) != FileType::RegularFile {
            return Err(ApiError::new(StatusCode::CONFLICT, "the path changed while it was being opened; try again"));
        }
        // Opened non-blocking against FIFOs; a regular file's reads are not affected, but clear it anyway.
        let flags = rustix::fs::fcntl_getfl(&fd)?;
        rustix::fs::fcntl_setfl(&fd, flags - rustix::fs::OFlags::NONBLOCK)?;
        Ok(Opened {
            file: std::fs::File::from(fd),
            size: st.st_size as u64,
            mtime: mtime(&st),
            modified: system_time(st.st_mtime as i64, st.st_mtime_nsec as i64),
            mime,
            path,
        })
    }
}

/// Flask's send_file(conditional=True): ETag and Last-Modified, 304 and 412, one byte range, streamed from the open
/// file. `max_age` 0 means "ask again every time", as the file routes do; the icons are cached for a day.
pub async fn send_file(opened: Opened, headers: &HeaderMap, download: bool, max_age: u64, csp: bool) -> ApiResult<Response> {
    let name = opened.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let check = adler32::adler32(opened.path.as_os_str().as_bytes()).unwrap_or(0);
    let etag = format!("{}-{}-{}", py_float(opened.mtime), opened.size, check);
    let mut h = HeaderMap::new();
    let set = |h: &mut HeaderMap, k: header::HeaderName, v: String| {
        if let Ok(v) = HeaderValue::from_str(&v) {
            h.insert(k, v);
        }
    };
    set(&mut h, header::CONTENT_DISPOSITION, content_disposition(&name, download));
    if max_age > 0 {
        set(&mut h, header::CACHE_CONTROL, format!("public, max-age={max_age}"));
    } else {
        set(&mut h, header::CACHE_CONTROL, "no-cache, max-age=0".into());
    }
    set(&mut h, header::EXPIRES, http_date(SystemTime::now() + Duration::from_secs(max_age)));
    set(&mut h, header::ETAG, format!("\"{etag}\""));
    set(&mut h, header::ACCEPT_RANGES, "bytes".into());
    if csp {
        // A user's own HTML or SVG is served from this origin: unsandboxed, it could script the file manager.
        set(&mut h, header::CONTENT_SECURITY_POLICY,
            "sandbox; default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'".into());
    }

    let mut status = StatusCode::OK;
    let (mut start, mut end) = (0, opened.size);
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let mut partial = false;
    if let Some(range) = range.filter(|_| opened.size > 0) {
        let processable = headers.get(header::IF_RANGE).is_none() || !resource_modified(headers, &etag, opened.modified, true);
        if processable {
            match parse_range(range, opened.size) {
                Ranged::Part(s, e) => {
                    (start, end, partial, status) = (s, e, true, StatusCode::PARTIAL_CONTENT);
                    set(&mut h, header::CONTENT_RANGE, format!("bytes {s}-{}/{}", e - 1, opened.size));
                }
                Ranged::Unsatisfiable => {
                    return Err(ApiError::new(StatusCode::RANGE_NOT_SATISFIABLE, "The server cannot provide the requested range."));
                }
            }
        }
    }
    if !partial && !resource_modified(headers, &etag, opened.modified, false) {
        let code = if parse_etags(headers.get(header::IF_MATCH).and_then(|v| v.to_str().ok())).is_some() {
            StatusCode::PRECONDITION_FAILED
        } else {
            StatusCode::NOT_MODIFIED
        };
        return Ok((code, h).into_response());
    }
    set(&mut h, header::CONTENT_TYPE, content_type(&opened.mime));
    set(&mut h, header::LAST_MODIFIED, http_date(opened.modified));
    set(&mut h, header::CONTENT_LENGTH, (end - start).to_string());

    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::from_std(opened.file);
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start)).await.map_err(ApiError::from)?;
    }
    let stream = tokio_util::io::ReaderStream::with_capacity(file.take(end - start), 256 * 1024);
    Ok((status, h, Body::from_stream(stream)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_like_python() {
        for (n, t) in [("x.txt", Some("text/plain")), ("x.TXT", Some("text/plain")), ("x.gz", None),
                       ("x.tar.gz", Some("application/x-tar")), ("x.tgz", Some("application/x-tar")),
                       ("x.mov", Some("video/quicktime")), ("x.svg", Some("image/svg+xml")), ("Makefile", None),
                       ("x.pdf", Some("application/pdf"))] {
            assert_eq!(guess_type(n).as_deref(), t, "{n}");
        }
    }

    #[test]
    fn disposition_like_werkzeug() {
        assert_eq!(content_disposition("a.txt", false), "inline; filename=a.txt");
        assert_eq!(content_disposition("a b.txt", true), "attachment; filename=\"a b.txt\"");
        assert_eq!(content_disposition("é ü.txt", true), "attachment; filename=\"e u.txt\"; filename*=UTF-8''%C3%A9%20%C3%BC.txt");
    }

    #[test]
    fn ranges_like_werkzeug() {
        let part = |v: &str| match parse_range(v, 18) {
            Ranged::Part(s, e) => Some((s, e)),
            _ => None,
        };
        assert_eq!(part("bytes=2-4"), Some((2, 5)));
        assert_eq!(part("bytes=10-"), Some((10, 18)));
        assert_eq!(part("bytes=-4"), Some((14, 18)));
        assert_eq!(part(" BYTES = 1-2"), Some((1, 3)));
        assert_eq!(part("bytes=5-100"), Some((5, 18)));
        for bad in ["bytes=0-1,3-4", "bytes=999-", "garbage", "bytes=4-2", "items=0-1", "bytes=-0", "bytes=+1-2", "bytes=-40"] {
            assert_eq!(part(bad), None, "{bad}");
        }
    }

    #[test]
    fn floats_like_repr() {
        assert_eq!(py_float(1795564847.4096694), "1795564847.4096694");
        assert_eq!(py_float(1795564847.0), "1795564847.0");
    }

    #[test]
    fn live_photos() {
        let names = ["IMG_1.HEIC", "IMG_1.JPG", "IMG_1.MOV", "IMG_2.jpg", "big.jpg", "big.mov"];
        let sizes = HashMap::from([("IMG_1.MOV", 10), ("big.mov", 100)]);
        let live = live_photo_videos(&names, &sizes, 50);
        assert_eq!(live, HashMap::from([("IMG_1.HEIC".to_string(), "IMG_1.MOV".to_string())]));
    }
}
