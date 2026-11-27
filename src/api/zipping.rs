//! Making zip archives: `/api/zip` (GET or a plain-form POST; the archive is sent as it is made) and `/api/zip-save`
//! (written beside the items, then renamed into place).
//!
//! Every member is read from a descriptor that `open_checked()` opened (no link followed on the way), never by path.

use std::cell::Cell;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{header, Method};
use axum::response::Response;
use rustix::fs::FileType;
use serde_json::{json, Value};
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

use crate::api::ops::{free_name, FreeStyle};
use crate::api::{ok, JsonBody};
use crate::app::{blocking, heavy, heavy_owned, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::security::names::media_kind;
use crate::security::paths::{open_checked, Guard, Want};

static MAX_ZIP_BYTES: LazyLock<u64> =
    LazyLock::new(|| std::env::var("PCMANFM_MAX_ZIP_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(12288u64) * 1024 * 1024);

/// A member: the file on disk, its name in the archive, and its lstat (size, mode, mtime).
struct Member {
    path: PathBuf,
    arc: String,
}

/// The name each source gets at the top of an archive. Items picked from different folders can share a name; the later
/// ones get " (2)", " (3)" so none replaces another.
pub(crate) fn top_names(sources: &[PathBuf]) -> Vec<String> {
    let mut used = HashSet::new();
    let mut out = Vec::new();
    for src in sources {
        let base = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut name = base.clone();
        let mut n = 1;
        // Asked once per source, not once per clash: a hundred files named alike stat'ed the same file 5,000 times.
        let split = used.contains(&name.to_lowercase()) && src.is_file() && base.trim_start_matches('.').contains('.');
        while used.contains(&name.to_lowercase()) {
            n += 1;
            name = match (split, base.rfind('.')) {
                (true, Some(i)) => format!("{} ({n}).{}", &base[..i], &base[i + 1..]),
                _ => format!("{base} ({n})"),
            };
        }
        used.insert(name.to_lowercase());
        out.push(name);
    }
    out
}

/// ([members], [empty folder names], left out): the size ceiling is checked before a byte is written, because a zip
/// cut off half way is corrupt rather than incomplete.
fn zip_members(app: &App, g: &Guard, sources: &[PathBuf]) -> ApiResult<(Vec<Member>, Vec<String>, u64)> {
    let skipped = Cell::new(0u64);
    let (mut members, mut empties, mut total) = (Vec::new(), Vec::new(), 0u64);
    for (src, top) in sources.iter().zip(top_names(sources)) {
        let lst = std::fs::symlink_metadata(src);
        // (path, name in the zip, size when the walk already stat'ed it as a regular file)
        let found: Vec<(PathBuf, String, Option<u64>)> = if src.is_file() || lst.as_ref().is_ok_and(|m| m.file_type().is_symlink()) {
            g.block_if_secret(src, "archiving")?; // R476: a zip is a download
            vec![(src.clone(), top.clone(), None)]
        } else {
            let mut budget = app.settings.max_archive_entries as i64;
            let mut found = Vec::new();
            // Every folder the walk met, so the empty ones can go in as folder entries (a folder's file list alone loses them).
            let mut dirs: Vec<PathBuf> = Vec::new();
            if let Ok(fd) = open_checked(g.folders, src, Want::Dir) {
                let hidden = |n: &str| {
                    let h = g.hidden_from_walk(n);
                    if h {
                        skipped.set(skipped.get() + 1);
                    }
                    h
                };
                crate::fsops::walk(std::os::fd::AsFd::as_fd(&fd), Instant::now() + Duration::from_secs(600), &mut budget, &hidden, |w| {
                    if crate::fsops::file_type(&w.st) == FileType::RegularFile {
                        let rel: PathBuf = w.rel.iter().chain(std::iter::once(&w.name)).collect();
                        found.push((src.join(&rel), format!("{top}/{}", rel.to_string_lossy()), Some(w.st.st_size as u64)));
                    } else if w.is_dir() {
                        dirs.push(w.rel.iter().chain(std::iter::once(&w.name)).collect());
                    }
                });
            }
            if budget < 0 {
                return Err(ApiError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, "too many files to archive"));
            }
            if found.is_empty() {
                empties.push(format!("{top}/"));
            } else {
                let paths: Vec<PathBuf> = found.iter().map(|f| f.0.clone()).collect();
                empties.extend(empty_leaves(&top, src, &dirs, &paths));
            }
            found
        };
        for (path, arc, walked) in found {
            if !g.folders.match_entry(&path).is_some_and(|e| e.read) || g.is_secret_file(&path) {
                skipped.set(skipped.get() + 1);
                continue;
            }
            // A file the walk met is a regular file of known size, read through its folder's descriptor: opening it
            // again from the allowlist root, component by component, only to learn its size doubled the opens.
            if let Some(len) = walked {
                // Still counted out up front when it cannot be read (an unreadable file now fails the archive).
                if rustix::fs::access(&path, rustix::fs::Access::READ_OK).is_err() {
                    skipped.set(skipped.get() + 1);
                    continue;
                }
                total += len;
                if total > *MAX_ZIP_BYTES {
                    return Err(ApiError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, "selection is too large to archive"));
                }
                members.push(Member { path, arc });
                continue;
            }
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                continue;
            }
            // A file it cannot open (no read permission, gone meanwhile) was left out while writing without being
            // counted, so the zip looked complete. It is counted here, before a byte is written.
            let Ok(len) = open_checked(g.folders, &path, Want::File).and_then(|fd| Ok(std::fs::File::from(fd).metadata()?.len())) else {
                skipped.set(skipped.get() + 1);
                continue;
            };
            total += len;
            if total > *MAX_ZIP_BYTES {
                return Err(ApiError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, "selection is too large to archive"));
            }
            members.push(Member { path, arc });
        }
    }
    Ok((members, empties, skipped.get()))
}

/// The folders under `src` with nothing below them that the archive keeps (no file, no other folder), as `top/rel/`
/// entries. A folder holding only links or hidden names counts as empty, as it will be once extracted.
fn empty_leaves(top: &str, src: &Path, dirs: &[PathBuf], found: &[PathBuf]) -> Vec<String> {
    let mut covered: std::collections::HashSet<&Path> = std::collections::HashSet::new();
    for path in found {
        let mut p = path.strip_prefix(src).ok().and_then(Path::parent);
        while let Some(d) = p.filter(|d| !d.as_os_str().is_empty()) {
            if !covered.insert(d) {
                break; // its parents are in already
            }
            p = d.parent();
        }
    }
    for d in dirs {
        let mut p = d.parent();
        while let Some(x) = p.filter(|x| !x.as_os_str().is_empty()) {
            if !covered.insert(x) {
                break;
            }
            p = x.parent();
        }
    }
    dirs.iter().filter(|d| !covered.contains(d.as_path())).map(|d| format!("{top}/{}/", d.to_string_lossy())).collect()
}

/// Media and archives are already compressed: deflating them again costs seconds of CPU per file on a Pi for nothing.
fn packed(name: &str) -> bool {
    matches!(media_kind(name), Some("image" | "video" | "audio" | "archive" | "pdf"))
}

/// zipfile's ZipInfo.from_file(strict_timestamps=False): local time, clamped to what a zip can hold.
fn zip_time(mtime: i64) -> zip::DateTime {
    use chrono::{Datelike, TimeZone, Timelike};
    let t = chrono::Local.timestamp_opt(mtime, 0).earliest();
    let made = t.and_then(|t| {
        if t.year() < 1980 {
            return zip::DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).ok();
        }
        if t.year() > 2107 {
            return zip::DateTime::from_date_and_time(2107, 12, 31, 23, 59, 58).ok();
        }
        zip::DateTime::from_date_and_time(t.year() as u16, t.month() as u8, t.day() as u8, t.hour() as u8, t.minute() as u8, t.second() as u8).ok()
    });
    made.unwrap_or_default()
}

/// Writes the archive, streamed or into a file (one function: the two copies had already begun to differ). A member
/// that can no longer be opened fails the archive: skipped quietly, the zip looked complete without it.
fn write_members<W: Write + io::Seek>(zw: &mut zip::ZipWriter<W>, g: &Guard, members: &[Member], empties: &[String]) -> io::Result<()> {
    for name in empties {
        // zipfile.writestr(name, ""): a deflated, empty entry with the folder bits.
        let o = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated).compression_level(Some(1)).unix_permissions(0o40775);
        zw.start_file(name.as_str(), o).map_err(io::Error::other)?;
    }
    for m in members {
        let fd = open_checked(g.folders, &m.path, Want::File)
            .map_err(|_| io::Error::other(format!("{} could no longer be read", m.arc)))?;
        let mut f = std::fs::File::from(fd);
        let meta = f.metadata()?;
        use std::os::unix::fs::MetadataExt;
        let method = if packed(&m.arc) { CompressionMethod::Stored } else { CompressionMethod::Deflated };
        let mut o = SimpleFileOptions::default()
            .compression_method(method)
            .last_modified_time(zip_time(meta.mtime()))
            .unix_permissions(meta.mode())
            .large_file(meta.len() >= 0xFFFF_FFFF);
        if method == CompressionMethod::Deflated {
            o = o.compression_level(Some(1));
        }
        zw.start_file(m.arc.as_str(), o).map_err(io::Error::other)?;
        io::copy(&mut f, zw)?;
    }
    Ok(())
}

/// Hands the archive to the response as it is written; fails once the client has gone, which stops the work.
struct ChanWriter {
    tx: tokio::sync::mpsc::Sender<Result<Bytes, io::Error>>,
    buf: Vec<u8>,
}

impl ChanWriter {
    fn send(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let data = Bytes::from(std::mem::take(&mut self.buf));
        self.tx.blocking_send(Ok(data)).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the client went away"))
    }
}

impl Write for ChanWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= 256 * 1024 {
            self.send()?;
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.send()
    }
}

/// _zip_sources(): the folder an archive belongs to, and what goes in it.
fn zip_sources(g: &Guard, base_raw: Option<&str>, names: &[String], paths: &[String]) -> ApiResult<(PathBuf, Vec<PathBuf>)> {
    if !paths.is_empty() {
        // Items picked from several folders (search results): full paths; the archive sits beside the first.
        let sources = paths.iter().map(|p| g.resolve(Some(p), Perm::Read, true).map(|r| r.path)).collect::<ApiResult<Vec<_>>>()?;
        let base = sources[0].parent().map(Path::to_path_buf).unwrap_or_default();
        return Ok((base, sources));
    }
    let base = g.resolve(base_raw, Perm::Read, false)?.path;
    if names.is_empty() {
        return Ok((base.clone(), vec![base]));
    }
    if !base.is_dir() {
        return Err(ApiError::bad("not a folder"));
    }
    let sources = names
        .iter()
        .map(|n| {
            let v = g.valid_name_str(n)?;
            Ok(g.resolve(Some(&base.join(v).to_string_lossy()), Perm::Read, true)?.path)
        })
        .collect::<ApiResult<Vec<_>>>()?;
    Ok((base, sources))
}

fn name_text(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// request.values: the query, then (for a form POST) the form, each key's values in that order.
async fn values(req: Request) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = req.uri().query().map(|q| form_urlencoded_pairs(q.as_bytes())).unwrap_or_default();
    let is_form = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|c| c.to_lowercase().starts_with("application/x-www-form-urlencoded"));
    if req.method() == Method::POST && is_form {
        if let Ok(b) = axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
            out.extend(form_urlencoded_pairs(&b));
        }
    }
    out
}

fn form_urlencoded_pairs(b: &[u8]) -> Vec<(String, String)> {
    serde_urlencoded::from_bytes::<Vec<(String, String)>>(b).unwrap_or_default()
}

pub async fn zip(State(app): State<Arc<App>>, req: Request) -> ApiResult<Response> {
    let permit = heavy_owned(&app).await?;
    let vals = values(req).await;
    let get = |k: &str| vals.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
    let list = |k: &str| vals.iter().filter(|(a, _)| a == k).map(|(_, v)| v.clone()).collect::<Vec<_>>();
    let (base_raw, names, paths, want) = (get("path").unwrap_or_default(), list("names"), list("paths"), get("name"));
    let a = app.clone();
    let (base, sources, members, empties, skipped) = blocking(move || {
        a.with_guard(|g| {
            let (base, sources) = zip_sources(g, Some(&base_raw), &names, &paths)?;
            let (members, empties, skipped) = zip_members(&a, g, &sources)?;
            Ok((base, sources, members, empties, skipped))
        })
    })
    .await?;
    let name = want.filter(|w| !w.is_empty()).unwrap_or_else(|| if sources.len() == 1 { name_text(&sources[0]) } else { name_text(&base) });
    static UNSAFE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"[\\/\x00-\x1f"]"#).unwrap());
    let mut name = UNSAFE.replace_all(&name, "_").into_owned();
    if name.is_empty() {
        name = "archive".into();
    }
    let file = if name.ends_with(".zip") { name } else { format!("{name}.zip") };
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, io::Error>>(8);
    let failed = tx.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit; // held until the archive is out, or the client went away
        app.with_guard(|g| {
            let mut zw = zip::ZipWriter::new_stream(ChanWriter { tx, buf: Vec::new() });
            let done = write_members(&mut zw, g, &members, &empties)
                .and_then(|_| zw.finish().map_err(io::Error::other))
                .and_then(|mut w| w.flush());
            if let Err(e) = done {
                // The body ends in an error, so the browser reports a failed download: ended quietly, the cut-off
                // zip was saved as if it were whole.
                let _ = failed.blocking_send(Err(e));
            }
        })
    });
    let mut rx = rx;
    let body = axum::body::Body::from_stream(futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx)));
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "application/zip")
        .header(header::CONTENT_DISPOSITION, crate::api::files::content_disposition(&file, true))
        .header("X-Left-Out", skipped.to_string())
        .body(body)
        .expect("response"))
}

pub async fn zip_save(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let _permit = heavy(&app).await?;
    let a = app.clone();
    blocking(move || {
        let app = a;
        let body = body.object()?;
        let names = body.get("names").filter(|v| crate::api::truthy(Some(v))).cloned().unwrap_or(json!([]));
        let paths = body.get("paths").filter(|v| crate::api::truthy(Some(v))).cloned().unwrap_or(json!([]));
        let (Value::Array(names), Value::Array(paths)) = (names, paths) else {
            return Err(ApiError::bad("names must be a non-empty list"));
        };
        if names.is_empty() && paths.is_empty() {
            return Err(ApiError::bad("names must be a non-empty list"));
        }
        let strs = |v: &[Value]| v.iter().map(|x| x.as_str().map(str::to_string).ok_or_else(|| ApiError::bad("invalid name"))).collect::<ApiResult<Vec<_>>>();
        let (names, paths) = (strs(&names)?, strs(&paths)?);
        app.with_guard(|g| {
            let raw = match body.get("path") {
                None => Some(""),
                Some(v) => v.as_str(),
            };
            let (base, sources) = zip_sources(g, raw, &names, &paths)?;
            g.resolve(Some(&base.to_string_lossy()), Perm::Write, false)?;
            let wanted = match body.get("name").filter(|v| crate::api::truthy(Some(v))) {
                Some(v) => v.as_str().map(str::to_string).ok_or_else(|| ApiError::bad("invalid name"))?,
                None => format!("{}.zip", if sources.len() == 1 { name_text(&sources[0]) } else { name_text(&base) }),
            };
            let wanted = g.valid_name_str(&wanted)?;
            let dir = open_checked(g.folders, &base, Want::Dir)?;
            let name = free_name(&dir, &if wanted.ends_with(".zip") { wanted.clone() } else { format!("{wanted}.zip") }, FreeStyle::Number)?;
            g.require_target_writable(&base.join(&name))?;
            let (members, empties, skipped) = zip_members(&app, g, &sources)?;
            let tmp = crate::fsops::temp_name(".pcmanfm-");
            let made = (|| -> io::Result<()> {
                let f = rustix::fs::openat(&dir, &tmp, rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::CREATE | rustix::fs::OFlags::EXCL | rustix::fs::OFlags::CLOEXEC, rustix::fs::Mode::from_raw_mode(0o600))?;
                let mut zw = zip::ZipWriter::new(std::fs::File::from(f));
                write_members(&mut zw, g, &members, &empties)?;
                let f = zw.finish().map_err(io::Error::other)?;
                f.sync_all()?;
                rustix::fs::fchmod(&f, rustix::fs::Mode::from_raw_mode(0o644))?;
                // Never over a file made under this name since free_name() picked it.
                crate::fsops::rename_noreplace(&dir, &tmp, &dir, std::ffi::OsStr::new(&name))
            })();
            if let Err(e) = made {
                let _ = rustix::fs::unlinkat(&dir, &tmp, rustix::fs::AtFlags::empty());
                if e.kind() == io::ErrorKind::AlreadyExists {
                    return Err(ApiError::new(axum::http::StatusCode::CONFLICT, format!("{name} was created meanwhile; try again")));
                }
                return Err(e.into());
            }
            let path = base.join(&name);
            Ok(ok(json!({"status": "ok", "name": name, "path": path.to_string_lossy(), "left_out": skipped})))
        })
    })
    .await
}
