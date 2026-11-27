//! What an archive holds, from its index or headers alone: no member is ever unpacked, so listing cannot inflate a
//! zip bomb. `/api/archive`, and the `archive` part of `/api/meta`.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// lsar's answers: time and size. A listing of 100 000 entries is about 50 MB of JSON.
pub const LSAR_SECONDS: f64 = 30.0;
pub const LSAR_MAX: usize = 96 * 1024 * 1024;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{json, Value};

use crate::api::ok;
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::ApiError;
use crate::security::paths::{open_checked, Want};

const TAR_SUFFIXES: &[&str] = &[".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar.xz", ".txz"];
const UNAR_EXT: &[&str] = &[".rar", ".7z"];
const LIST_SECONDS: u64 = 15;

pub struct Listing {
    pub kind: String,
    pub entries: Vec<Value>,
    pub count: usize,
    pub uncompressed: Option<u64>,
    pub truncated: bool,
    pub partial: bool,
}

impl Listing {
    fn to_json(&self) -> Value {
        json!({"kind": self.kind, "entries": self.entries, "count": self.count, "uncompressed": self.uncompressed,
               "truncated": self.truncated, "partial": self.partial})
    }
}

struct Acc {
    entries: Vec<Value>,
    count: usize,
    bytes: u64,
    sized: bool,
    limit: usize,
}

impl Acc {
    fn add(&mut self, member: &str, size: Option<u64>, is_dir: bool) {
        self.count += 1;
        match size {
            None => self.sized = false,
            // Sizes are the archive's own claim: a crafted one summed past u64 and wrapped to a small total.
            Some(s) if !is_dir => self.bytes = self.bytes.saturating_add(s),
            _ => {}
        }
        if self.entries.len() < self.limit {
            let name = member.trim_end_matches('/');
            self.entries.push(json!({"name": name, "size": if is_dir { None } else { size }, "is_dir": is_dir}));
        }
    }
}

fn lower_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// `limit` entries are returned (all are counted); with `quick` a compressed tar, which has no index, is not tried.
pub fn archive_listing(file: std::fs::File, path: &Path, limit: usize, quick: bool, max_entries: usize) -> Option<Listing> {
    let name = lower_name(path);
    let mut acc = Acc { entries: Vec::new(), count: 0, bytes: 0, sized: true, limit };
    let mut partial = false;
    let kind: String;
    if name.ends_with(".zip") {
        kind = "zip".into();
        let mut zf = zip::ZipArchive::new(file).ok()?;
        let total = zf.len();
        for i in 0..total {
            // One damaged entry ends the listing there (partial), instead of hiding the whole archive's contents.
            let Ok(m) = zf.by_index_raw(i) else {
                partial = true;
                break;
            };
            let nm = m.name().map(|c| c.into_owned()).unwrap_or_default();
            acc.add(&nm, Some(m.size()), m.is_dir());
            // A central directory of millions of entries was walked whole: the same ceiling as a tar.
            if acc.count >= max_entries {
                partial = i + 1 < total;
                break;
            }
        }
    } else if TAR_SUFFIXES.iter().any(|s| name.ends_with(s)) {
        kind = "tar".into();
        if quick && !name.ends_with(".tar") {
            return None;
        }
        let deadline = Instant::now() + Duration::from_secs(LIST_SECONDS);
        let mut file = file;
        let mut magic = [0u8; 6];
        let n = file.read(&mut magic).ok()?;
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(0)).ok()?;
        let reader: Box<dyn Read> = if magic[..n].starts_with(&[0x1f, 0x8b]) {
            Box::new(flate2::read::MultiGzDecoder::new(file))
        } else if magic[..n].starts_with(b"BZh") {
            Box::new(bzip2::read::MultiBzDecoder::new(file))
        } else if magic[..n].starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
            Box::new(xz2::read::XzDecoder::new(file))
        } else {
            Box::new(file)
        };
        let mut ar = tar::Archive::new(reader);
        for e in ar.entries().ok()? {
            // A tar cut short or damaged half way (a download that did not finish) lists what came before the
            // damage as partial; only a tar with no readable entry at all is not a tar.
            let Some((member, size, is_dir)) = e.ok().and_then(|e| {
                let h = e.header();
                let (is_file, is_dir) = (h.entry_type().is_file(), h.entry_type().is_dir());
                let size = if is_file { h.size().ok()? } else { 0 };
                Some((e.path().ok()?.to_string_lossy().into_owned(), size, is_dir))
            }) else {
                if acc.count == 0 {
                    return None;
                }
                partial = true;
                break;
            };
            acc.add(&member, Some(size), is_dir);
            if Instant::now() > deadline || acc.count >= max_entries {
                partial = true;
                break;
            }
        }
    } else if name.ends_with(".gz") || name.ends_with(".bz2") || name.ends_with(".xz") {
        // One compressed file. It is named, not inflated just to learn its size.
        kind = "compressed".into();
        let base = path.file_name()?.to_string_lossy().into_owned();
        acc.add(&base[..base.rfind('.')?], None, false);
    } else if UNAR_EXT.iter().any(|e| name.ends_with(e)) {
        kind = name[name.rfind('.')? + 1..].to_string();
        // R491: lsar gets a time limit and an output cap, like every other tool the app runs.
        let out = crate::api::media::run_capture_with("lsar", &["-json".into(), path.as_os_str().to_os_string()], &[], None, LSAR_SECONDS, LSAR_MAX)?;
        let v: Value = serde_json::from_slice(&out).ok()?;
        for e in v.get("lsarContents")?.as_array()? {
            let n = e.get("XADFileName").and_then(Value::as_str).unwrap_or("");
            let is_dir = e.get("XADIsDirectory").and_then(Value::as_bool).unwrap_or(false);
            // A member lsar gives no size for is of unknown size, not empty: the total is then unknown too.
            let size = e.get("XADFileSize").and_then(Value::as_u64).or(is_dir.then_some(0));
            acc.add(n, size, is_dir);
        }
    } else {
        return None;
    }
    let truncated = acc.count > acc.entries.len();
    Some(Listing { kind, entries: acc.entries, count: acc.count, uncompressed: acc.sized.then_some(acc.bytes), truncated, partial })
}

pub async fn archive(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> Result<Response, ApiError> {
    blocking(move || {
        app.with_guard(|g| {
            let r = g.resolve(q.get("path").map(String::as_str), Perm::Read, false)?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_file()) {
                return Err(ApiError::bad("not a file"));
            }
            g.block_if_secret(&r.path, "archive listing")?;
            let fd = open_checked(g.folders, &r.path, Want::File)?;
            let l = archive_listing(std::fs::File::from(fd), &r.path, app.settings.max_archive_list, false, app.settings.max_archive_entries)
                .ok_or_else(|| ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "not an archive this server can list"))?;
            let mut v = l.to_json();
            v["path"] = json!(r.path.to_string_lossy());
            Ok(ok(v))
        })
    })
    .await
}
