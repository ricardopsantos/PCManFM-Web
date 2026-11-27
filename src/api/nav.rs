//! Navigation by time and content: `/api/recent`, `/api/by-date`, `/api/duplicates`, `/api/folder-types`, the file
//! index they share, and the marker that drops it after a change.
//!
//! The index marker is the Python edition's own (`state/index-gen`): a change made through either edition drops the
//! listing in both.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Query, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rustix::fs::FileType;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::api::files::{ctime, mtime};
use crate::api::find::py_float;
use crate::api::ok;
use crate::app::{blocking, heavy, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::security::names::media_kind;
use crate::security::paths::{open_checked, Guard, Want};

use super::search::{entry_info_path, search_roots, Cancel, Scan, MAX_RESULTS};

type Params = Query<HashMap<String, String>>;

fn env_num<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

static INDEX_SECONDS: LazyLock<f64> = LazyLock::new(|| env_num("PCMANFM_INDEX_SECONDS", 60.0));
static MAX_DUP_SECONDS: LazyLock<f64> = LazyLock::new(|| env_num("PCMANFM_MAX_DUP_SECONDS", 60.0));
static MAX_FOLDER_TYPES_ENTRIES: LazyLock<i64> = LazyLock::new(|| env_num("PCMANFM_MAX_FOLDER_TYPES_ENTRIES", 20000));
const DUP_HEAD_BYTES: u64 = 64 * 1024;
const FOLDER_KINDS: &[&str] = &["archive", "audio", "document", "image", "text", "video"];

/// Writes that never touch a file a listing describes leave the index alone.
const NO_INDEX_DROP: &[&str] = &["/api/favorites", "/api/pinned-files", "/api/ext/tokens", "/api/exists", "/api/saved-searches"];

fn marker(app: &App) -> PathBuf {
    app.settings.state_dir.join("index-gen")
}

fn marker_stamp(app: &App) -> i128 {
    std::fs::metadata(marker(app)).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128)
}

/// After a change made through the app, drop the index (as the Python edition's drop_index_after_change).
pub async fn drop_index_after_change(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let changing = matches!(*req.method(), Method::POST | Method::PUT | Method::DELETE | Method::PATCH);
    let path = req.uri().path().to_string();
    let resp = next.run(req).await;
    if changing && path.starts_with("/api/") && resp.status().as_u16() < 400 && !NO_INDEX_DROP.iter().any(|p| path.starts_with(p)) && !path.ends_with("-cache") {
        let m = marker(&app);
        let _ = std::fs::create_dir_all(&app.settings.state_dir);
        let _ = std::fs::write(m, crate::fsops::random_hex(16));
    }
    resp
}

/// (path, mtime, ctime) of every file under the search roots, and whether the scan was cut short.
pub struct FileIndex {
    pub files: Vec<(String, f64, f64)>,
    pub timed_out: bool,
}

struct Cached {
    marker: i128,
    at: Instant,
    value: Arc<FileIndex>,
}

static INDEX: LazyLock<Mutex<HashMap<String, Cached>>> = LazyLock::new(Default::default);
static BUILDS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = LazyLock::new(Default::default);

fn config_stamp(app: &App) -> i128 {
    std::fs::metadata(&app.settings.config_path).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128)
}

/// _file_index(): built once per INDEX_SECONDS and per change; concurrent callers share one build, one per key.
pub fn file_index(app: &App, g: &Guard, roots: &[PathBuf]) -> Arc<FileIndex> {
    let build = || {
        let mut files = Vec::new();
        let scan = Scan { app, guard: g, seconds: None, entries: None, scan: true, cancel: None, prune: None, until: None, readable_only: true };
        let st = scan.run(roots, |f| {
            if FileType::from_raw_mode(f.st.st_mode as _) != FileType::Directory {
                files.push((f.path.to_string_lossy().into_owned(), mtime(f.st), ctime(f.st)));
            }
            true
        });
        Arc::new(FileIndex { files, timed_out: st.timed_out })
    };
    if *INDEX_SECONDS <= 0.0 {
        return build();
    }
    let key = format!("{:?}|{}", roots, config_stamp(app));
    let fresh = |cache: &HashMap<String, Cached>| {
        cache.get(&key).filter(|c| c.marker == marker_stamp(app) && c.at.elapsed().as_secs_f64() < *INDEX_SECONDS).map(|c| c.value.clone())
    };
    if let Some(v) = fresh(&INDEX.lock().unwrap()) {
        return v;
    }
    let lock = BUILDS.lock().unwrap().entry(key.clone()).or_default().clone();
    let _one = lock.lock().unwrap();
    // The build lock is wanted only while someone builds: every key (one per set of roots and config change) left
    // its lock in the map for good. The last holder takes it out (the map's own reference plus ours make two).
    let _forget = Forget(&key, &lock);
    if let Some(v) = fresh(&INDEX.lock().unwrap()) {
        return v;
    }
    let m = marker_stamp(app);
    let value = build();
    let mut cache = INDEX.lock().unwrap();
    cache.retain(|_, c| c.marker == m);
    // R492: at most 4 indexes, and together no more entries than one full walk may find (an index is ~300 bytes an
    // entry: four of a million each would be over a gigabyte).
    let budget = (app.settings.max_walk_entries.max(1) as usize).saturating_sub(value.files.len());
    while cache.len() >= 4 || cache.values().map(|c| c.value.files.len()).sum::<usize>() > budget {
        let Some(oldest) = cache.iter().min_by_key(|(_, c)| c.at).map(|(k, _)| k.clone()) else { break };
        cache.remove(&oldest);
    }
    cache.insert(key.clone(), Cached { marker: m, at: Instant::now(), value: value.clone() });
    value
}

/// Takes a build lock out of BUILDS when no other caller holds a reference to it.
struct Forget<'a>(&'a str, &'a Arc<Mutex<()>>);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        let mut b = BUILDS.lock().unwrap();
        if Arc::strong_count(self.1) <= 2 && b.get(self.0).is_some_and(|l| Arc::ptr_eq(l, self.1)) {
            b.remove(self.0);
        }
    }
}

#[cfg(test)]
pub fn build_locks() -> usize {
    BUILDS.lock().unwrap().len()
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Python's min() and max() of two floats: the first unless the second compares past it (so a NaN never wins).
fn pmin(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}
fn pmax(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

/// (the newest MAX_RESULTS entries in the window, how many matched, whether the scan was cut short).
fn time_window(app: &App, g: &Guard, q: &HashMap<String, String>, lo: f64, hi: f64, by_ctime: bool) -> ApiResult<(Vec<Value>, usize, bool)> {
    let roots = search_roots(g, q)?;
    let idx = file_index(app, g, &roots);
    let mut hits: Vec<(f64, &str)> = idx
        .files
        .iter()
        .map(|(p, m, c)| (if by_ctime { *c } else { *m }, p.as_str()))
        .filter(|(t, _)| lo <= *t && *t <= hi)
        .collect();
    // sort(reverse=True) is stable: equal times keep their walk order.
    hits.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let entries = hits.iter().take(*MAX_RESULTS).filter_map(|(_, p)| entry_info_path(g, Path::new(p))).collect();
    Ok((entries, hits.len(), idx.timed_out))
}

pub async fn recent(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    blocking(move || {
        let hours = py_float(q.get("hours").map(String::as_str).unwrap_or("24")).ok_or_else(|| ApiError::bad("invalid hours"))?;
        let hours = pmax(0.1, pmin(24.0 * 365.0, hours));
        let by_ctime = q.get("field").map(String::as_str) == Some("ctime");
        let t = now();
        app.with_guard(|g| {
            let (entries, matched, timed_out) = time_window(&app, g, &q, t - hours * 3600.0, t + 60.0, by_ctime)?;
            Ok(ok(json!({"entries": entries, "matched": matched, "truncated": matched > *MAX_RESULTS, "timed_out": timed_out})))
        })
    })
    .await
}

/// time.strptime(value, "%Y-%m-%d"): a four-digit year, month and day with or without their leading zero.
fn strptime_day(value: &str) -> Option<chrono::NaiveDate> {
    static DAY: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^(\d{4})-(1[0-2]|0[1-9]|[1-9])-(3[01]|[12]\d|0[1-9]|[1-9]| [1-9])$").unwrap());
    let c = DAY.captures(value)?;
    chrono::NaiveDate::from_ymd_opt(c[1].parse().ok()?, c[2].parse().ok()?, c[3].trim().parse().ok()?)
}

fn canonical_day(d: chrono::NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// _parse_when(): epoch seconds, or a day (local midnight; with `end`, its last second).
fn parse_when(value: &str, end: bool) -> ApiResult<f64> {
    use chrono::TimeZone;
    if let Some(f) = py_float(value) {
        return Ok(f);
    }
    let day = strptime_day(value).ok_or_else(|| ApiError::bad("dates must be YYYY-MM-DD or epoch seconds"))?;
    let t = chrono::Local
        .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
        .earliest()
        .ok_or_else(|| ApiError::bad("dates must be YYYY-MM-DD or epoch seconds"))?
        .timestamp() as f64;
    Ok(if end { t + 86399.0 } else { t })
}

enum Answer {
    Done(Response),
}

/// Photos and videos whose own capture date (EXIF / QuickTime) falls on or between two days, newest first. The file
/// system's date is no use here: it is usually when the file was copied onto this machine. Capture dates are read a
/// folder at a time through the same cache as the capture-date sort.
fn capture_window(app: &App, g: &Guard, lo_day: &str, hi_day: &str) -> ApiResult<(Vec<Value>, bool)> {
    let (lo, hi) = (format!("{lo_day}T00:00:00"), format!("{hi_day}T23:59:59"));
    let roots = search_roots(g, &HashMap::new())?;
    let idx = file_index(app, g, &roots);
    let mut timed_out = idx.timed_out;
    let mut order: Vec<String> = Vec::new();
    let mut by_folder: HashMap<String, Vec<String>> = HashMap::new();
    for (path, _, _) in &idx.files {
        let (folder, name) = match path.rfind('/') {
            Some(0) => ("/".to_string(), path[1..].to_string()),
            Some(i) => (path[..i].to_string(), path[i + 1..].to_string()),
            None => continue,
        };
        if matches!(media_kind(&name), Some("image" | "video")) {
            by_folder.entry(folder.clone()).or_insert_with(|| {
                order.push(folder);
                Vec::new()
            }).push(name);
        }
    }
    let deadline = Instant::now() + Duration::from_secs_f64(app.settings.max_walk_seconds.max(0.0));
    let mut entries: Vec<(String, Value)> = Vec::new();
    for folder in &order {
        if Instant::now() > deadline {
            timed_out = true;
            break;
        }
        let dates = match crate::api::photos::folder_capture_dates(app, g, Path::new(folder)) {
            Ok(d) => d,
            Err(e) if e.status == StatusCode::NOT_IMPLEMENTED => return Err(e),
            Err(_) => continue,
        };
        for name in &by_folder[folder] {
            let Some(taken) = dates.get(name) else { continue };
            if lo.as_str() <= taken.as_str() && taken.as_str() <= hi.as_str() {
                if let Some(mut info) = entry_info_path(g, &Path::new(folder).join(name)) {
                    info["capture"] = json!(taken);
                    entries.push((taken.clone(), info));
                }
            }
        }
    }
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    Ok((entries.into_iter().map(|(_, v)| v).collect(), timed_out))
}

pub async fn by_date(State(app): State<Arc<App>>, req: Request) -> Response {
    let q: HashMap<String, String> = Query::<HashMap<String, String>>::try_from_uri(req.uri()).map(|Query(q)| q).unwrap_or_default();
    let a = app.clone();
    let answer = blocking(move || {
        if q.get("field").map(String::as_str) == Some("capture") {
            // Written back as YYYY-MM-DD: the days are compared as text with the capture dates (and each other), and
            // "2025-6-1" sorted after "2025-12-01", so an unpadded day gave an empty or a refused window.
            let day = |v: String, what: &str| -> ApiResult<String> {
                strptime_day(&v).map(canonical_day).ok_or_else(|| ApiError::bad(format!("{what} must be a day like 2019-07-31")))
            };
            let lo = day(q.get("from").filter(|v| !v.is_empty()).cloned().unwrap_or_else(|| "1900-01-01".into()), "from")?;
            let hi = day(q.get("to").filter(|v| !v.is_empty()).cloned().unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string()), "to")?;
            if hi < lo {
                return Err(ApiError::bad("to is before from"));
            }
            return a.with_guard(|g| {
                let (entries, timed_out) = capture_window(&a, g, &lo, &hi)?;
                let n = entries.len();
                Ok(Answer::Done(ok(json!({"entries": entries.into_iter().take(*MAX_RESULTS).collect::<Vec<_>>(), "matched": n,
                                           "truncated": n > *MAX_RESULTS, "timed_out": timed_out, "field": "capture"}))))
            });
        }
        let lo = parse_when(q.get("from").map(String::as_str).unwrap_or("0"), false)?;
        let hi = match q.get("to") {
            Some(v) => parse_when(v, true)?,
            None => now() + 60.0,
        };
        a.with_guard(|g| {
            let (entries, matched, timed_out) = time_window(&a, g, &q, lo, hi, false)?;
            Ok(Answer::Done(ok(json!({"entries": entries, "matched": matched, "truncated": matched > *MAX_RESULTS,
                                       "timed_out": timed_out, "field": "mtime"}))))
        })
    })
    .await;
    match answer {
        Ok(Answer::Done(r)) => r,
        Err(e) => e.into_response(),
    }
}

/// int() of a query value: surrounding spaces, a sign and "_" between digits allowed.
fn py_int(raw: &str) -> Option<i64> {
    let t = raw.trim();
    let digits = t.trim_start_matches(['+', '-']);
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") || !digits.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return None;
    }
    t.replace('_', "").parse().ok()
}

enum Hashed {
    Hex(String),
    Late,
    Failed,
}

/// SHA-256 of the first `limit` bytes, or of all of it until `deadline`. The file is opened as checked (no link
/// followed on the way), not by its path again.
fn hash_file(g: &Guard, path: &str, limit: Option<u64>, deadline: Option<Instant>) -> Hashed {
    let Ok(fd) = open_checked(g.folders, Path::new(path), Want::File) else { return Hashed::Failed };
    let mut f = std::fs::File::from(fd);
    let mut h = Sha256::new();
    // A head hash reads 64 KiB: a 1 MiB buffer for each of thousands of candidates was 16x the memory traffic.
    let mut buf = vec![0u8; limit.map_or(1024 * 1024, |l| (l as usize).clamp(1, 1024 * 1024))];
    let mut left = limit;
    loop {
        let want = left.map_or(buf.len(), |l| (l as usize).min(buf.len()));
        if want == 0 {
            break;
        }
        let n = match f.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return Hashed::Failed,
        };
        h.update(&buf[..n]);
        if let Some(l) = left.as_mut() {
            *l -= n as u64;
        }
        if limit.is_none() && deadline.is_some_and(|d| Instant::now() > d) {
            return Hashed::Late;
        }
    }
    Hashed::Hex(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A dict that keeps insertion order, as the Python code's setdefault() grouping does.
struct Groups<K, V> {
    order: Vec<(K, Vec<V>)>,
    at: HashMap<K, usize>,
}

impl<K: std::hash::Hash + Eq + Clone, V> Groups<K, V> {
    fn new() -> Self {
        Groups { order: Vec::new(), at: HashMap::new() }
    }
    fn push(&mut self, k: K, v: V) {
        match self.at.get(&k) {
            Some(&i) => self.order[i].1.push(v),
            None => {
                self.at.insert(k.clone(), self.order.len());
                self.order.push((k, vec![v]));
            }
        }
    }
}

pub async fn duplicates(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    let _permit = heavy(&app).await?;
    let a = app.clone();
    blocking(move || {
        let app = a;
        if q.get("path").is_none_or(|p| p.is_empty()) {
            return Err(ApiError::bad("missing path"));
        }
        let min_bytes = py_int(q.get("min_bytes").map(String::as_str).unwrap_or("1024")).ok_or_else(|| ApiError::bad("invalid min_bytes"))?.max(1);
        let cancel = Cancel::from_query(&app, &q);
        app.with_guard(|g| {
            let roots = search_roots(g, &q)?;
            // One deadline from before the walk, as in Python (its walk is lazy and runs inside the timed loop).
            let deadline = Instant::now() + Duration::from_secs_f64(*MAX_DUP_SECONDS);
            let mut by_size: Groups<i64, (String, f64)> = Groups::new();
            let mut seen = HashSet::new();
            let mut scanned = 0u64;
            let scan = Scan { app: &app, guard: g, seconds: None, entries: None, scan: true, cancel: cancel.as_ref(), prune: None, until: None, readable_only: true };
            let state = scan.run(&roots, |f| {
                if FileType::from_raw_mode(f.st.st_mode as _) != FileType::RegularFile {
                    return true;
                }
                scanned += 1;
                let size = f.st.st_size as i64;
                let inode = (f.st.st_dev, f.st.st_ino);
                if size < min_bytes || seen.contains(&inode) {
                    return true;
                }
                seen.insert(inode);
                by_size.push(size, (f.path.to_string_lossy().into_owned(), mtime(f.st)));
                true
            });
            let mut candidates: Vec<(i64, Vec<(String, f64)>)> = by_size.order.into_iter().filter(|(_, f)| f.len() > 1).collect();
            candidates.sort_by_key(|(size, files)| std::cmp::Reverse(size.saturating_mul(files.len() as i64 - 1)));
            let mut groups: Vec<(i64, Value)> = Vec::new();
            let mut hashed_out = false;
            'sizes: for (size, files) in candidates {
                if Instant::now() > deadline {
                    hashed_out = true;
                    break 'sizes;
                }
                let mut by_head: Groups<String, (String, f64)> = Groups::new();
                for (p, m) in files {
                    if let Hashed::Hex(h) = hash_file(g, &p, Some(DUP_HEAD_BYTES), None) {
                        by_head.push(h, (p, m));
                    }
                }
                for (_, same_head) in by_head.order {
                    if same_head.len() < 2 {
                        continue;
                    }
                    let mut by_full: Groups<String, (String, f64)> = Groups::new();
                    for (p, m) in same_head {
                        if Instant::now() > deadline {
                            hashed_out = true;
                            break;
                        }
                        match hash_file(g, &p, None, Some(deadline)) {
                            Hashed::Hex(h) => by_full.push(h, (p, m)),
                            Hashed::Late => {
                                hashed_out = true;
                                break;
                            }
                            Hashed::Failed => continue,
                        }
                    }
                    for (digest, mut same) in by_full.order {
                        if same.len() > 1 {
                            same.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(&b.0)));
                            let wasted = size.saturating_mul(same.len() as i64 - 1);
                            let files: Vec<Value> = same
                                .iter()
                                .map(|(p, m)| json!({"path": p, "name": Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), "mtime": m}))
                                .collect();
                            groups.push((wasted, json!({"sha256": digest, "size": size, "count": same.len(), "wasted": wasted, "files": files})));
                        }
                    }
                }
            }
            groups.sort_by_key(|(w, _)| std::cmp::Reverse(*w));
            let total = groups.len();
            let wasted: i64 = groups.iter().fold(0i64, |a, (w, _)| a.saturating_add(*w));
            let shown: Vec<Value> = groups.into_iter().take(*MAX_RESULTS).map(|(_, v)| v).collect();
            Ok(ok(json!({"groups": shown, "group_count": total, "truncated": total > *MAX_RESULTS, "wasted": wasted,
                         "files_scanned": scanned, "timed_out": state.timed_out || hashed_out, "cancelled": state.cancelled})))
        })
    })
    .await
}

fn kind_of_name(name: &str) -> Option<&'static str> {
    match media_kind(name) {
        Some("pdf") => Some("document"),
        k => k,
    }
}

pub async fn folder_types(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    blocking(move || {
        app.with_guard(|g| {
            let r = g.resolve(q.get("path").map(String::as_str), Perm::Read, false)?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_dir()) {
                return Err(ApiError::bad("not a folder"));
            }
            let (skip_paths, skip_names) = super::search::scan_skips(&app, &r.path);
            let deadline = Instant::now() + Duration::from_secs_f64(app.settings.max_walk_seconds.max(0.0));
            let fd = open_checked(g.folders, &r.path, Want::Dir)?;
            let mut children: Vec<(String, std::ffi::OsString)> = crate::fsops::names(&fd)
                .unwrap_or_default()
                .into_iter()
                .map(|n| (n.to_string_lossy().into_owned(), n))
                .collect();
            children.sort_by_key(|(n, _)| n.to_lowercase());
            let mut folders = serde_json::Map::new();
            let (mut truncated, mut timed_out) = (false, false);
            for (name, raw) in children {
                if g.hidden_from_walk(&name) || !crate::fsops::is_real_dir(&fd, &raw) {
                    continue;
                }
                let child = r.path.join(&raw);
                if skip_names.contains(&name.to_lowercase()) || skip_paths.contains(child.to_string_lossy().as_ref()) || !g.path_allowed(&child, Perm::Read) {
                    continue;
                }
                let mut found: BTreeSet<&'static str> = BTreeSet::new();
                let scan = Scan { app: &app, guard: g, seconds: None, entries: Some(*MAX_FOLDER_TYPES_ENTRIES), scan: true, cancel: None, prune: None, until: Some(deadline), readable_only: false };
                let st = scan.run(std::slice::from_ref(&child), |f| {
                    if FileType::from_raw_mode(f.st.st_mode as _) == FileType::RegularFile {
                        if let Some(k) = kind_of_name(f.name).filter(|k| FOLDER_KINDS.contains(k)) {
                            found.insert(k);
                            if found.len() == FOLDER_KINDS.len() {
                                return false;
                            }
                        }
                    }
                    true
                });
                if st.budget_out {
                    truncated = true;
                }
                if Instant::now() > deadline {
                    timed_out = true;
                }
                folders.insert(name, json!(found.into_iter().collect::<Vec<_>>()));
                if timed_out {
                    break;
                }
            }
            Ok(ok(json!({"path": r.path.to_string_lossy(), "folders": folders, "truncated": truncated, "timed_out": timed_out})))
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ints_and_days_like_python() {
        assert_eq!(py_int(" +12 "), Some(12));
        assert_eq!(py_int("1_000"), Some(1000));
        assert_eq!(py_int("1.5"), None);
        assert!(strptime_day("2025-6-1").is_some());
        assert!(strptime_day("2025-02-30").is_none());
        assert!(strptime_day("25-06-01").is_none());
    }

    #[test]
    fn min_max_like_python() {
        assert_eq!(pmin(8760.0, f64::NAN), 8760.0);
        assert_eq!(pmax(0.1, 5.0), 5.0);
    }
}

/// Entries held by the cached indexes (R492's test).
#[cfg(test)]
pub fn cached_entries() -> usize {
    INDEX.lock().unwrap().values().map(|c| c.value.files.len()).sum()
}
