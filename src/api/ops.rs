//! The routes that change files: mkdir, rename, move, copy, duplicate, write, upload, delete, plus exists.
//!
//! Each check is the Python edition's, in its order and with its messages. The change itself then goes through the
//! descriptor of the folder it happens in (`open_parent()`), never through the path again, so a folder swapped for a
//! symlink after the check makes the change fail rather than land outside the allowlist.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{FromRequest, Multipart, Query, Request, State};
use axum::http::{header, StatusCode};
use axum::response::Response;
use serde_json::{json, Map, Value};
use tokio::io::AsyncWriteExt;

use crate::api::state::state_paths_changed;
use crate::api::trash::move_to_trash;
use crate::api::{ok, py_json, truthy, JsonBody};
use crate::app::{blocking, heavy, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::fsops;
use crate::security::names::splitext;
use crate::security::paths::{open_checked, Guard, Want};

fn conflict(message: &str) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, message)
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn lexists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

pub(crate) fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

fn name_of(p: &Path) -> &OsStr {
    p.file_name().unwrap_or_default()
}

/// The folder `path` is in, opened through `open_checked()`, and the name `path` has there.
pub fn open_parent(g: &Guard, path: &Path) -> ApiResult<(OwnedFd, OsString)> {
    let parent = path.parent().unwrap_or(Path::new("/"));
    Ok((open_checked(g.folders, parent, Want::Dir)?, name_of(path).to_os_string()))
}

#[derive(Clone, Copy)]
pub enum FreeStyle {
    /// "a copy.txt", "a copy 2.txt": Duplicate, and "keep both" for a copy or move.
    Copy,
    /// "a (2).txt", "a (3).txt": uploads and restores.
    Number,
}

/// A name not yet used in `dir`.
pub fn free_name(dir: impl AsFd, name: &str, style: FreeStyle) -> ApiResult<String> {
    if !fsops::lexists(&dir, OsStr::new(name)) {
        return Ok(name.to_string());
    }
    let (stem, suffix) = splitext(name);
    for n in 1..10000 {
        let tag = match style {
            FreeStyle::Copy if n == 1 => " copy".to_string(),
            FreeStyle::Copy => format!(" copy {n}"),
            FreeStyle::Number => format!(" ({})", n + 1),
        };
        let candidate = format!("{stem}{tag}{suffix}");
        if !fsops::lexists(&dir, OsStr::new(&candidate)) {
            return Ok(candidate);
        }
    }
    Err(conflict("could not find a free name"))
}

/// A file, folder or link about to be moved, copied or removed.
pub(crate) fn source(g: &Guard, raw: Option<&Value>, perm: Perm) -> ApiResult<PathBuf> {
    let path = g.resolve(raw.and_then(Value::as_str), perm, true)?.path;
    if !lexists(&path) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "not found"));
    }
    if g.is_root(&path) {
        return Err(ApiError::bad("an allowlisted root folder cannot be changed from here"));
    }
    Ok(path)
}

fn dest_dir(g: &Guard, raw: Option<&str>) -> ApiResult<PathBuf> {
    let dest = g.resolve(raw, Perm::Write, false)?.path;
    if !dest.is_dir() {
        return Err(ApiError::bad("destination is not a folder"));
    }
    Ok(dest)
}

/// The rules copy_ignore() applies to every folder of a copied tree.
fn copy_skip<'a>(g: &'a Guard<'a>) -> impl Fn(&Path, &OsStr) -> bool + 'a {
    let unreadable_nested = g.folders.entries.iter().any(|e| !e.read);
    move |base: &Path, name: &OsStr| {
        let p = base.join(name);
        g.hidden_from_walk(&name.to_string_lossy())
            // R476: a secret file inside a copied folder stays behind, as copying the file itself is refused.
            || g.is_secret_file(&p)
            // A nested entry without read permission must not ride along in a copy of its parent.
            || (unreadable_nested && !g.path_allowed(&p, Perm::Read))
    }
}

/// The copy, with the file system's own answer kept apart (an EEXIST at the top means nothing was written).
fn copy_attempt(g: &Guard, src: &Path, target: &Path) -> ApiResult<std::io::Result<usize>> {
    let (sdir, sname) = open_parent(g, src)?;
    let (ddir, dname) = open_parent(g, target)?;
    let skip = copy_skip(g);
    let mut opts = fsops::CopyOptions { skip: &skip, left_out: 0 };
    // Built under a hidden name and renamed into place: a copy that fails midway (a pipe inside the folder, a full
    // disk) used to leave a half-copied folder or a cut-off file under the real name.
    let tmp = fsops::temp_name(".pcmanfm-copy-");
    let done = fsops::copy_item(sdir.as_fd(), &sname, src, ddir.as_fd(), &tmp, &mut opts)
        .and_then(|_| fsops::rename_noreplace(ddir.as_fd(), &tmp, ddir.as_fd(), &dname));
    if done.is_err() {
        let _ = fsops::remove(ddir.as_fd(), &tmp);
    }
    Ok(done.map(|_| opts.left_out))
}

/// Runs `act` at the settled target. Another request may take that name between the check and the create (two
/// "keep both" copies at once): the create is exclusive and fails before writing anything, so the conflict is settled
/// again (the next free name, or the usual 409) rather than answered as a server error.
fn land<T>(app: &App, g: &Guard, src: &Path, target: PathBuf, mode: Option<&str>,
           mut act: impl FnMut(&Path) -> ApiResult<std::io::Result<T>>) -> ApiResult<Result<(PathBuf, T), Response>> {
    let mut target = match settle_conflict(app, g, src, target, mode)? {
        Settle::Go(t) => t,
        Settle::Skip => return Ok(Err(ok(json!({"status": "skipped", "path": s(src)})))),
        Settle::Conflict(r) => return Ok(Err(r)),
    };
    for _ in 0..50 {
        g.require_target_writable(&target)?;
        match act(&target)? {
            Ok(v) => return Ok(Ok((target, v))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match settle_conflict(app, g, src, target.clone(), mode)? {
                Settle::Go(t) => target = t,
                Settle::Skip => return Ok(Err(ok(json!({"status": "skipped", "path": s(src)})))),
                Settle::Conflict(r) => return Ok(Err(r)),
            },
            Err(e) => return Err(e.into()),
        }
    }
    Err(conflict("could not find a free name"))
}

enum Settle {
    Go(PathBuf),
    Skip,
    Conflict(Response),
}

/// What to do when the target of a copy or move exists. "replace" sends the existing file to the trash first, so it
/// stays restorable; a folder is never replaced, on either side, as that would trade a whole tree for one name.
fn settle_conflict(app: &App, g: &Guard, src: &Path, target: PathBuf, mode: Option<&str>) -> ApiResult<Settle> {
    let Some(mode) = mode.filter(|m| ["error", "skip", "rename", "replace"].contains(m)) else {
        return Err(ApiError::bad("invalid on_conflict"));
    };
    if !lexists(&target) {
        return Ok(Settle::Go(target));
    }
    let folder = real_dir(&target) || real_dir(src);
    match mode {
        "skip" => return Ok(Settle::Skip),
        "rename" => {
            let (dir, name) = open_parent(g, &target)?;
            let free = free_name(&dir, &name.to_string_lossy(), FreeStyle::Copy)?;
            return Ok(Settle::Go(target.with_file_name(free)));
        }
        "replace" if !folder => {
            g.resolve(Some(&s(&target)), Perm::Delete, true)?;
            let (dir, name) = open_parent(g, &target)?;
            move_to_trash(app, dir.as_fd(), &name, &target, false)?;
            return Ok(Settle::Go(target));
        }
        _ => {}
    }
    let name = name_of(&target).to_string_lossy();
    let message = if mode == "replace" {
        "a folder is never replaced: keep both or skip".to_string()
    } else {
        format!("{name} already exists in the destination")
    };
    Ok(Settle::Conflict(py_json(StatusCode::CONFLICT, &json!({"error": message, "conflict": name, "is_dir": folder}))))
}

/// `body.get(key, default)` for on_conflict: a string, or None (invalid) for anything else.
fn mode_or(body: &Map<String, Value>, default: &str) -> Option<String> {
    match body.get("on_conflict") {
        None => Some(default.to_string()),
        Some(Value::String(m)) => Some(m.clone()),
        Some(_) => None,
    }
}

pub async fn exists(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let body = body.object()?;
    let paths: Vec<String> = match body.get("paths") {
        Some(Value::Array(a)) if a.len() <= 5000 && a.iter().all(Value::is_string) => {
            a.iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect()
        }
        _ => return Err(ApiError::bad("paths must be a list of at most 5000 paths")),
    };
    blocking(move || {
        let out: Vec<bool> = app.with_guard(|g| {
            paths.iter().map(|p| g.resolve(Some(p), Perm::Read, true).is_ok_and(|r| lexists(&r.path))).collect()
        });
        Ok(ok(json!({"exists": out})))
    })
    .await
}

pub async fn mkdir(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let body = body.object()?;
    blocking(move || {
        app.with_guard(|g| {
            let parent = g.resolve(body.get("path").and_then(Value::as_str), Perm::Write, false)?.path;
            if !parent.is_dir() {
                return Err(ApiError::bad("not a folder"));
            }
            let name = g.valid_name(body.get("name"))?;
            let target = parent.join(&name);
            g.require_target_writable(&target)?;
            if lexists(&target) {
                return Err(conflict("a file or folder with that name already exists"));
            }
            let dir = open_checked(g.folders, &parent, Want::Dir)?;
            match rustix::fs::mkdirat(&dir, name.as_str(), rustix::fs::Mode::from_raw_mode(0o777)) {
                Err(rustix::io::Errno::EXIST) => return Err(conflict("a file or folder with that name already exists")),
                r => r?,
            }
            Ok(ok(json!({"status": "ok", "path": s(&target)})))
        })
    })
    .await
}

pub async fn rename(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let body = body.object()?;
    blocking(move || {
        let (src, target) = app.with_guard(|g| -> ApiResult<(PathBuf, PathBuf)> {
            let src = source(g, body.get("path"), Perm::Write)?;
            let name = g.valid_name(body.get("name"))?;
            let target = src.with_file_name(&name);
            if target == src {
                return Ok((src.clone(), src));
            }
            if real_dir(&src) {
                g.refuse_if_holds_entry(&src)?;
            }
            g.require_target_writable(&target)?;
            if lexists(&target) {
                return Err(conflict("a file or folder with that name already exists"));
            }
            let (dir, old) = open_parent(g, &src)?;
            match fsops::rename_noreplace(&dir, &old, &dir, OsStr::new(&name)) {
                Err(e) if e.raw_os_error() == Some(rustix::io::Errno::EXIST.raw_os_error()) => {
                    return Err(conflict("a file or folder with that name already exists"));
                }
                r => r?,
            }
            Ok((src, target))
        })?;
        if target == src {
            return Ok(ok(json!({"status": "ok", "path": s(&src)})));
        }
        state_paths_changed(&app, &s(&src), Some(&s(&target)));
        Ok(ok(json!({"status": "ok", "path": s(&target), "name": name_of(&target).to_string_lossy()})))
    })
    .await
}

pub async fn move_(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let body = body.object()?;
    blocking(move || {
        let moved = app.with_guard(|g| -> ApiResult<Result<(PathBuf, PathBuf), Response>> {
            // Moving out of a folder removes it there: "move" at the source, write at the destination.
            let dest = dest_dir(g, body.get("dest_dir").and_then(Value::as_str))?;
            let src = source(g, body.get("src"), Perm::Move)?;
            if real_dir(&src) {
                g.require_tree_perm(&src, Perm::Move)?;
                g.refuse_if_holds_entry(&src)?;
                if dest.starts_with(&src) {
                    return Err(ApiError::bad("cannot move a folder into itself"));
                }
            }
            g.valid_name_str(&name_of(&src).to_string_lossy())?;
            let target = dest.join(name_of(&src));
            if target == src {
                return Ok(Err(ok(json!({"status": "ok", "path": s(&src)}))));
            }
            g.require_target_writable(&target)?;
            let landed = land(&app, g, &src, target, mode_or(&body, "error").as_deref(), |t| {
                let (sdir, sname) = open_parent(g, &src)?;
                let (ddir, dname) = open_parent(g, t)?;
                Ok(fsops::move_item(sdir.as_fd(), &sname, &src, ddir.as_fd(), &dname, false))
            })?;
            Ok(landed.map(|(target, ())| (src, target)))
        })?;
        match moved {
            Err(early) => Ok(early),
            Ok((src, target)) => {
                state_paths_changed(&app, &s(&src), Some(&s(&target)));
                Ok(ok(json!({"status": "ok", "path": s(&target), "name": name_of(&target).to_string_lossy()})))
            }
        }
    })
    .await
}

pub async fn copy(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let body = body.object()?;
    let gate = app.clone();
    let _permit = heavy(&gate).await?;
    blocking(move || {
        app.with_guard(|g| {
            let src = source(g, body.get("src"), Perm::Read)?;
            g.block_if_secret(&src, "copying")?;
            let dest = dest_dir(g, body.get("dest_dir").and_then(Value::as_str))?;
            if real_dir(&src) && dest.starts_with(&src) {
                return Err(ApiError::bad("cannot copy a folder into itself"));
            }
            g.valid_name_str(&name_of(&src).to_string_lossy())?;
            let target = dest.join(name_of(&src));
            let mode = match body.get("on_conflict") {
                v if truthy(v) => v.and_then(Value::as_str).map(str::to_string),
                _ => Some(if truthy(body.get("rename")) { "rename" } else { "error" }.to_string()),
            };
            if target == src && mode.as_deref() == Some("replace") {
                return Err(ApiError::bad("a file cannot replace itself"));
            }
            g.require_target_writable(&target)?;
            let (target, left_out) = match land(&app, g, &src, target, mode.as_deref(), |t| copy_attempt(g, &src, t))? {
                Ok(done) => done,
                Err(early) => return Ok(early),
            };
            Ok(ok(json!({"status": "ok", "path": s(&target), "name": name_of(&target).to_string_lossy(), "left_out": left_out})))
        })
    })
    .await
}

pub async fn duplicate(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let body = body.object()?;
    blocking(move || {
        app.with_guard(|g| {
            let src = source(g, body.get("path"), Perm::Read)?;
            g.block_if_secret(&src, "copying")?; // R476: /api/copy refused it, Duplicate did not
            let parent = src.parent().unwrap_or(Path::new("/"));
            g.resolve(Some(&s(parent)), Perm::Write, false)?;
            let (dir, _) = open_parent(g, &src)?;
            let mut tries = 0;
            let (name, target, left_out) = loop {
                let name = free_name(&dir, &name_of(&src).to_string_lossy(), FreeStyle::Copy)?;
                let target = parent.join(&name);
                g.require_target_writable(&target)?;
                match copy_attempt(g, &src, &target)? {
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 50 => tries += 1, // taken meanwhile
                    r => break (name, target, r?),
                }
            };
            Ok(ok(json!({"status": "ok", "path": s(&target), "name": name, "left_out": left_out})))
        })
    })
    .await
}

fn ns(sec: i64, nsec: i64) -> i128 {
    sec as i128 * 1_000_000_000 + nsec as i128
}

/// float(expected) as Python reads it, for expected_mtime.
fn py_float_of(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(t) => t.trim().replace('_', "").parse().ok(),
        _ => None,
    }
}

pub async fn write(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let body = body.object()?;
    let Some(Value::String(content)) = body.get("content") else {
        return Err(ApiError::bad("content must be a string"));
    };
    let too_large = content.len() > app.settings.max_write_bytes;
    if too_large {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "content too large"));
    }
    blocking(move || {
        app.with_guard(|g| {
            let resolved = g.resolve(body.get("path").and_then(Value::as_str), Perm::Write, false)?.path;
            g.block_if_secret(&resolved, "saving")?;
            g.valid_name_str(&name_of(&resolved).to_string_lossy())?;
            if resolved.is_dir() {
                return Err(ApiError::bad("path is a folder"));
            }
            if !resolved.parent().is_some_and(Path::is_dir) {
                return Err(ApiError::new(StatusCode::NOT_FOUND, "parent folder does not exist"));
            }
            let create = truthy(body.get("create"));
            if create && lexists(&resolved) {
                return Err(conflict("a file with that name already exists"));
            }
            if let Some(expected) = body.get("expected_mtime").filter(|v| !v.is_null()) {
                if !create {
                    let Ok(meta) = std::fs::metadata(&resolved) else {
                        return Err(conflict("the file was removed since it was opened"));
                    };
                    let Some(expected) = py_float_of(expected) else { return Err(ApiError::bad("invalid expected_mtime")) };
                    use std::os::unix::fs::MetadataExt;
                    let m = meta.mtime() as f64 + meta.mtime_nsec() as f64 * 1e-9;
                    if (m - expected).abs() >= 1e-6 {
                        return Err(conflict("the file changed on disk since it was opened"));
                    }
                }
            }
            let (dir, name) = open_parent(g, &resolved)?;
            let before = rustix::fs::statat(&dir, &name, rustix::fs::AtFlags::empty()).ok();
            let mode = before.as_ref().map(|b| b.st_mode as u32 & 0o7777).unwrap_or(0o644);
            let Some(Value::String(content)) = body.get("content") else { return Err(ApiError::bad("content must be a string")) };
            if before.as_ref().is_some_and(|b| b.st_mode as u32 & 0o222 == 0) {
                // A file nobody may write (chmod a-w) was replaced anyway: the save renames a new file over it.
                return Err(ApiError::refused("the file is read-only: its permissions allow no writing"));
            }
            if before.as_ref().is_some_and(|b| b.st_nlink > 1) {
                // A file with more than one name (a hard link): replacing it gave this name a new file and left the
                // other names with the old text. It is written in place, so every name sees the save.
                fsops::write_in_place(dir.as_fd(), &name, content.as_bytes())?;
            } else if create {
                // "New file": a file made under that name since the check above is not overwritten.
                match fsops::atomic_create(dir.as_fd(), &name, content.as_bytes(), mode) {
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(conflict("a file with that name already exists")),
                    r => r?,
                }
            } else {
                fsops::atomic_write(dir.as_fd(), &name, content.as_bytes(), mode)?;
            }
            let mut after = rustix::fs::statat(&dir, &name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)?;
            if let Some(b) = before {
                // Two saves inside one clock tick get the same timestamp, and the "changed since you opened it" check
                // would miss the second: every save is made visibly newer than the file it replaced.
                let (old, new) = (ns(b.st_mtime as i64, b.st_mtime_nsec as i64), ns(after.st_mtime as i64, after.st_mtime_nsec as i64));
                if new <= old {
                    let bumped = old + 1_000_000;
                    fsops::set_times(dir.as_fd(), &name, (after.st_atime as i64, after.st_atime_nsec as i64),
                                     ((bumped.div_euclid(1_000_000_000)) as i64, (bumped.rem_euclid(1_000_000_000)) as i64))?;
                    after = rustix::fs::statat(&dir, &name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)?;
                }
            }
            Ok(ok(json!({"status": "ok", "path": s(&resolved), "mtime": crate::api::files::mtime(&after)})))
        })
    })
    .await
}

pub async fn delete(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    blocking(move || {
        let (src, trashed) = app.with_guard(|g| -> ApiResult<(PathBuf, Option<String>)> {
            let src = source(g, Some(&json!(q.get("path").cloned().unwrap_or_default())), Perm::Delete)?;
            if real_dir(&src) {
                g.require_tree_perm(&src, Perm::Delete)?;
            }
            let (dir, name) = open_parent(g, &src)?;
            if q.get("permanent").map(String::as_str) == Some("1") {
                fsops::remove(dir.as_fd(), &name)?;
                return Ok((src, None));
            }
            let tid = move_to_trash(&app, dir.as_fd(), &name, &src, false)?;
            Ok((src, Some(tid)))
        })?;
        let dropped = state_paths_changed(&app, &s(&src), None);
        if let Some(tid) = &trashed {
            crate::api::trash::note_bookmarks(&app, tid, dropped);
        }
        Ok(ok(match trashed {
            Some(tid) => json!({"status": "ok", "trashed": tid}),
            None => json!({"status": "ok"}),
        }))
    })
    .await
}

// ------------------------------------------------------------------ upload

/// One uploaded file, spooled to `<state>/upload-tmp` while the request arrives; removed unless moved into place.
struct Spooled {
    dir: PathBuf,
    name: OsString,
    filename: String,
    moved: bool,
    /// Sent in parts (R502): stays in the spool until the request succeeds, so a name conflict costs no second send.
    keep: bool,
}

impl Drop for Spooled {
    fn drop(&mut self) {
        if !self.moved && !self.keep {
            let _ = std::fs::remove_file(self.dir.join(&self.name));
        }
    }
}

#[derive(Default)]
struct UploadForm {
    fields: HashMap<String, Vec<String>>,
    files: Vec<Spooled>,
}

impl UploadForm {
    fn first(&self, k: &str) -> Option<&str> {
        self.fields.get(k).and_then(|v| v.first()).map(String::as_str)
    }

    fn all(&self, k: &str) -> &[String] {
        self.fields.get(k).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// One text field of an upload (a relative path, a time): far more than any real one.
const MAX_FORM_FIELD: usize = 64 * 1024;
/// All text fields of one upload together (a folder of 100 000 files sends 100 000 paths).
const MAX_FORM_TEXT: usize = 32 * 1024 * 1024;

fn too_large() -> ApiError {
    ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "The data value transmitted exceeds the capacity limit.")
}

async fn read_upload(app: &App, req: Request) -> ApiResult<UploadForm> {
    let limit = app.settings.max_upload_bytes;
    let declared = req.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > limit) {
        return Err(too_large());
    }
    let multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("multipart/form-data"));
    let mut form = UploadForm::default();
    if !multipart {
        return Ok(form); // no form at all: as Flask, the checks below then refuse it
    }
    let mut mp = Multipart::from_request(req, &()).await.map_err(|_| ApiError::bad("The browser (or proxy) sent a request that this server could not understand."))?;
    let spool_dir = app.settings.state_dir.join("upload-tmp");
    tokio::fs::create_dir_all(&spool_dir).await?;
    let mut total: u64 = 0;
    let mut form_text = 0usize;
    let bad = |_| ApiError::bad("The browser (or proxy) sent a request that this server could not understand.");
    while let Some(mut field) = mp.next_field().await.map_err(bad)? {
        let key = field.name().unwrap_or_default().to_string();
        match field.file_name().map(str::to_string) {
            Some(filename) if key == "files" => {
                let name = fsops::temp_name("upload-");
                let mut out = tokio::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(spool_dir.join(&name)).await?;
                let spooled = Spooled { dir: spool_dir.clone(), name, filename, moved: false, keep: false };
                while let Some(chunk) = field.chunk().await.map_err(bad)? {
                    total += chunk.len() as u64;
                    if total > limit {
                        return Err(too_large());
                    }
                    out.write_all(&chunk).await?;
                }
                out.flush().await?;
                form.files.push(spooled);
            }
            Some(_) => {
                // A file under another name: read and dropped, as Flask leaves it in request.files.
                while let Some(chunk) = field.chunk().await.map_err(bad)? {
                    total += chunk.len() as u64;
                    if total > limit {
                        return Err(too_large());
                    }
                }
            }
            None => {
                // R485: a text field is read chunk by chunk against its own caps, never collected whole first (a
                // 10 GB "path" field was held in memory before the size was checked).
                let mut text = Vec::new();
                while let Some(chunk) = field.chunk().await.map_err(bad)? {
                    total += chunk.len() as u64;
                    form_text += chunk.len();
                    if total > limit || text.len() + chunk.len() > MAX_FORM_FIELD || form_text > MAX_FORM_TEXT {
                        return Err(too_large());
                    }
                    text.extend_from_slice(&chunk);
                }
                form.fields.entry(key).or_default().push(String::from_utf8(text).map_err(|_| ApiError::bad("The browser (or proxy) sent a request that this server could not understand."))?);
            }
        }
    }
    Ok(form)
}

/// The upload's own time ("lastModified", in milliseconds) on the file instead of "now", as os.utime() rounds it.
fn stamp(dir: impl AsFd, name: &OsStr, mtime: &str) {
    let Ok(ms) = mtime.trim().parse::<f64>() else { return };
    let t = ms / 1000.0;
    if !t.is_finite() || t.abs() > 9.2e18 {
        return;
    }
    let (mut sec, mut frac) = (t.trunc(), (t.fract() * 1e9).floor());
    if frac >= 1e9 {
        frac -= 1e9;
        sec += 1.0;
    } else if frac < 0.0 {
        frac += 1e9;
        sec -= 1.0;
    }
    let ts = rustix::fs::Timespec { tv_sec: sec as _, tv_nsec: frac as _ };
    let _ = rustix::fs::utimensat(dir, name, &rustix::fs::Timestamps { last_access: ts, last_modification: ts },
                                  rustix::fs::AtFlags::SYMLINK_NOFOLLOW);
}

/// mkdir -p of `parts` below `dir`, one opened folder at a time (never through a link).
fn make_dirs(dir: OwnedFd, parts: &[String]) -> ApiResult<OwnedFd> {
    let mut fd = dir;
    for p in parts {
        match rustix::fs::mkdirat(&fd, p.as_str(), rustix::fs::Mode::from_raw_mode(0o777)) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
        fd = fsops::open_dir(&fd, OsStr::new(p)).map_err(|e| match e.raw_os_error() {
            Some(n) if n == rustix::io::Errno::LOOP.raw_os_error() || n == rustix::io::Errno::NOTDIR.raw_os_error() => {
                ApiError::bad("a parent of the destination is not a folder")
            }
            _ => e.into(),
        })?;
    }
    Ok(fd)
}

fn split_rel(rel: &str) -> Vec<String> {
    rel.replace('\\', "/").split('/').filter(|p| !p.is_empty()).map(str::to_string).collect()
}

/// Puts the spooled file at `name`. Only a "replace" may land on a name that is taken: otherwise a file another
/// request made there after the conflict check is kept, and this upload is answered with a 409.
fn place_upload(file: &mut Spooled, dir: &OwnedFd, name: &str, mtime: &str, replace: bool) -> ApiResult<()> {
    let put = |from: BorrowedFd, a: &OsStr, to: BorrowedFd, b: &OsStr| {
        if replace { fsops::rename_replace(from, a, to, b) } else { fsops::rename_noreplace(from, a, to, b) }
    };
    let taken = |e: &std::io::Error| e.kind() == std::io::ErrorKind::AlreadyExists;
    let spool = fsops::open_own_dir(&file.dir)?;
    let same_disk = rustix::fs::fstat(&spool)?.st_dev == rustix::fs::fstat(dir)?.st_dev;
    if same_disk {
        rustix::fs::chmodat(&spool, &file.name, rustix::fs::Mode::from_raw_mode(0o644), rustix::fs::AtFlags::empty())?;
        stamp(&spool, &file.name, mtime);
        match put(spool.as_fd(), &file.name, dir.as_fd(), OsStr::new(name)) {
            Ok(()) => {
                file.moved = true;
                return Ok(());
            }
            Err(e) if e.raw_os_error() == Some(rustix::io::Errno::XDEV.raw_os_error()) => {}
            Err(e) if taken(&e) => return Err(conflict(&format!("{name} was created meanwhile; upload it again"))),
            Err(e) => return Err(e.into()),
        }
    }
    // Another disk: copied into a temporary file beside the target, then renamed over the name.
    let tmp = fsops::temp_name(".pcmanfm-");
    let mut opts = fsops::CopyOptions { skip: &|_, _| false, left_out: 0 };
    let done = fsops::copy_item(spool.as_fd(), &file.name, &file.dir.join(&file.name), dir.as_fd(), &tmp, &mut opts)
        .and_then(|_| {
            rustix::fs::chmodat(dir, &tmp, rustix::fs::Mode::from_raw_mode(0o644), rustix::fs::AtFlags::empty())?;
            stamp(dir, &tmp, mtime);
            put(dir.as_fd(), &tmp, dir.as_fd(), OsStr::new(name))
        });
    if let Err(e) = done {
        let _ = rustix::fs::unlinkat(dir, &tmp, rustix::fs::AtFlags::empty());
        if taken(&e) {
            return Err(conflict(&format!("{name} was created meanwhile; upload it again")));
        }
        return Err(e.into());
    }
    Ok(())
}

/// The largest part a client may send (R502). A part is held in memory, so this stays small.
pub const MAX_PART: usize = 16 * 1024 * 1024;

fn part_name(id: &str) -> ApiResult<OsString> {
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(ApiError::bad("invalid upload id"));
    }
    Ok(OsString::from(format!("part-{id}")))
}

fn part_gone() -> ApiError {
    ApiError::new(StatusCode::GONE, "the server no longer has the parts of this upload; send the file again")
}

/// The files of a finishing upload that were sent in parts: each `staged` field is "id:size".
fn take_staged(app: &App, form: &mut UploadForm) -> ApiResult<()> {
    let dir = app.settings.state_dir.join("upload-tmp");
    let mut seen = HashSet::new();
    for v in form.all("staged").to_vec() {
        let (id, size) = v.split_once(':').ok_or_else(|| ApiError::bad("invalid upload id"))?;
        let size: u64 = size.parse().map_err(|_| ApiError::bad("invalid upload size"))?;
        let name = part_name(id)?;
        if !seen.insert(name.clone()) {
            return Err(ApiError::bad("invalid upload id"));
        }
        let have = match std::fs::symlink_metadata(dir.join(&name)) {
            Ok(m) if m.is_file() => m.len(),
            _ => return Err(part_gone()),
        };
        if have != size {
            return Err(ApiError::bad("the upload is not complete"));
        }
        form.files.push(Spooled { dir: dir.clone(), name, filename: String::new(), moved: false, keep: true });
    }
    Ok(())
}

#[derive(serde::Deserialize)]
pub struct PartQuery {
    id: String,
    offset: u64,
    size: u64,
    path: String,
}

/// R502: one part of a big file. It is appended only at the end of what is stored, whole or not at all; any other
/// offset is answered 409 with `received`, from which the page goes on.
pub async fn upload_part(State(app): State<Arc<App>>, Query(q): Query<PartQuery>, body: bytes::Bytes) -> ApiResult<Response> {
    blocking(move || {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let name = part_name(&q.id)?;
        // The folder is checked on every part: a refusal comes before the bytes, not after the last of them.
        app.with_guard(|g| dest_dir(g, Some(&q.path)).map(|_| ()))?;
        let end = q.offset.saturating_add(body.len() as u64);
        if q.size > app.settings.max_upload_bytes {
            return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "The file is larger than the server accepts"));
        }
        if body.is_empty() || end > q.size {
            return Err(ApiError::bad("invalid part"));
        }
        let dir = app.settings.state_dir.join("upload-tmp");
        std::fs::create_dir_all(&dir)?;
        let vfs = rustix::fs::statvfs(&dir)?;
        if vfs.f_bavail.saturating_mul(vfs.f_frsize) < q.size.saturating_sub(q.offset) {
            return Err(ApiError::new(StatusCode::INSUFFICIENT_STORAGE, "Not enough disk space on the server for this file"));
        }
        let mut o = std::fs::OpenOptions::new();
        o.append(true).create(q.offset == 0).mode(0o600).custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        let mut f = match o.open(dir.join(&name)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(part_gone()),
            r => r?,
        };
        // A retry can arrive while the first try is still being written.
        rustix::fs::flock(&f, rustix::fs::FlockOperation::LockExclusive).map_err(std::io::Error::from)?;
        let have = f.metadata()?.len();
        if have != q.offset {
            return Ok(py_json(StatusCode::CONFLICT, &json!({"error": "unexpected part", "received": have})));
        }
        if let Err(e) = f.write_all(&body) {
            let _ = f.set_len(have);
            return Err(e.into());
        }
        Ok(ok(json!({"received": end})))
    })
    .await
}

#[derive(serde::Deserialize)]
pub struct PartId {
    id: String,
}

/// A cancelled upload's parts are dropped.
pub async fn upload_part_drop(State(app): State<Arc<App>>, Query(q): Query<PartId>) -> ApiResult<Response> {
    blocking(move || {
        let _ = std::fs::remove_file(app.settings.state_dir.join("upload-tmp").join(part_name(&q.id)?));
        Ok(ok(json!({"status": "ok"})))
    })
    .await
}

pub async fn upload(State(app): State<Arc<App>>, req: Request) -> ApiResult<Response> {
    let mut form = read_upload(&app, req).await?;
    blocking(move || {
        app.with_guard(|g| {
            take_staged(&app, &mut form)?;
            let dest = dest_dir(g, Some(form.first("path").unwrap_or("")))?;
            let mode = form.first("on_conflict").unwrap_or("error").to_string();
            if !["error", "skip", "replace", "rename"].contains(&mode.as_str()) {
                return Err(ApiError::bad("invalid on_conflict"));
            }
            let (rels, mtimes) = (form.all("paths").to_vec(), form.all("mtimes").to_vec());
            let mut checked = HashSet::new();
            let mut plan: Vec<(Vec<String>, PathBuf, String)> = Vec::new();
            for (i, f) in form.files.iter().enumerate() {
                let rel = rels.get(i).filter(|r| !r.is_empty()).cloned().unwrap_or_else(|| f.filename.clone());
                let parts = split_rel(&rel);
                if parts.is_empty() {
                    return Err(ApiError::bad("a file has no name"));
                }
                for p in &parts {
                    g.valid_name_str(p)?;
                }
                let target = parts.iter().fold(dest.clone(), |acc, p| acc.join(p));
                g.require_writable_parent(&target, &mut checked)?;
                plan.push((parts, target, mtimes.get(i).cloned().unwrap_or_default()));
            }
            let mut counts: HashMap<&PathBuf, usize> = HashMap::new();
            for (_, t, _) in &plan {
                *counts.entry(t).or_default() += 1;
            }
            let twice: std::collections::BTreeSet<String> =
                counts.iter().filter(|(_, n)| **n > 1).map(|(t, _)| name_of(t).to_string_lossy().into_owned()).collect();
            if !twice.is_empty() {
                return Ok(py_json(StatusCode::CONFLICT, &json!({"error": "the same name appears twice in this upload", "conflicts": twice})));
            }
            let conflicts: Vec<&PathBuf> = plan.iter().map(|(_, t, _)| t).filter(|t| lexists(t)).collect();
            let names = |v: &[&PathBuf]| -> Vec<String> { v.iter().map(|t| name_of(t).to_string_lossy().into_owned()).collect() };
            let dirs: Vec<&PathBuf> = conflicts.iter().copied().filter(|c| real_dir(c)).collect();
            if !dirs.is_empty() {
                // A file never replaces (or gets renamed around) a whole folder.
                return Ok(py_json(StatusCode::CONFLICT, &json!({"error": "a folder with that name already exists", "conflicts": names(&dirs)})));
            }
            if !conflicts.is_empty() && mode == "error" {
                // The whole batch is refused, so an upload never half-applies.
                return Ok(py_json(StatusCode::CONFLICT, &json!({"error": "some files already exist", "conflicts": names(&conflicts)})));
            }
            if mode == "replace" {
                for c in &conflicts {
                    g.resolve(Some(&s(c)), Perm::Delete, true)?;
                }
            }
            let (mut saved, mut replaced, mut skipped, mut results) = (vec![], vec![], vec![], vec![]);
            let dest_fd = || open_checked(g.folders, &dest, Want::Dir);
            // The folder the last file went into, kept open: a folder upload of 10 000 files re-checked the whole
            // path from the allowlist root and re-made every parent folder for each file.
            let mut last_dir: Option<(Vec<String>, OwnedFd)> = None;
            for ((parts, target, mtime), file) in plan.into_iter().zip(form.files.iter_mut()) {
                let mut name = parts.last().cloned().unwrap_or_default();
                let mut target = target;
                let mut outcome = "uploaded";
                let parents = &parts[..parts.len() - 1];
                if last_dir.as_ref().is_none_or(|(p, _)| p.as_slice() != parents) {
                    last_dir = Some((parents.to_vec(), make_dirs(dest_fd()?, parents)?));
                }
                let dir = &last_dir.as_ref().expect("set just above").1;
                if fsops::lexists(&dir, OsStr::new(&name)) {
                    match mode.as_str() {
                        "skip" => {
                            results.push(json!({"state": "skipped", "name": name}));
                            skipped.push(name);
                            continue;
                        }
                        "rename" => {
                            name = free_name(dir, &name, FreeStyle::Number)?;
                            target = target.with_file_name(&name);
                            outcome = "renamed";
                        }
                        _ => {
                            move_to_trash(&app, dir.as_fd(), OsStr::new(&name), &target, false)?;
                            replaced.push(name.clone());
                            outcome = "replaced";
                        }
                    }
                }
                place_upload(file, dir, &name, &mtime, outcome == "replaced")?;
                saved.push(s(&target));
                results.push(json!({"state": outcome, "name": name}));
            }
            // Placed or skipped: nothing sent in parts is needed any more.
            for f in form.files.iter_mut() {
                f.keep = false;
            }
            for rel in form.all("empty_dirs") {
                let parts = split_rel(rel);
                for p in &parts {
                    g.valid_name_str(p)?;
                }
                if !parts.is_empty() {
                    let target = parts.iter().fold(dest.clone(), |acc, p| acc.join(p));
                    g.require_writable_parent(&target.join("x"), &mut checked)?;
                    make_dirs(dest_fd()?, &parts)?;
                }
            }
            Ok(ok(json!({"status": "ok", "saved": saved, "replaced": replaced, "skipped": skipped, "results": results})))
        })
    })
    .await
}

#[allow(dead_code)]
fn _bytes(p: &Path) -> &[u8] {
    p.as_os_str().as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spooled(dir: &Path, body: &str) -> Spooled {
        let name = fsops::temp_name("upload-");
        std::fs::write(dir.join(&name), body).unwrap();
        Spooled { dir: dir.to_path_buf(), name, filename: "f".into(), moved: false, keep: false }
    }

    #[test]
    fn an_upload_never_lands_on_a_name_taken_meanwhile() {
        let d = std::env::temp_dir().join(format!("pcm-ops-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("spool")).unwrap();
        std::fs::create_dir_all(d.join("dest")).unwrap();
        std::fs::write(d.join("dest/a.txt"), "theirs").unwrap();
        let dest = fsops::open_own_dir(&d.join("dest")).unwrap();
        // made by another request after the conflict check: kept, and this upload is a 409
        let mut f = spooled(&d.join("spool"), "mine");
        let e = place_upload(&mut f, &dest, "a.txt", "", false).unwrap_err();
        assert_eq!(e.status, StatusCode::CONFLICT);
        assert_eq!(std::fs::read_to_string(d.join("dest/a.txt")).unwrap(), "theirs");
        drop(f);
        assert_eq!(std::fs::read_dir(d.join("spool")).unwrap().count(), 0, "the spool file is cleaned up");
        // a replace does land
        let mut f = spooled(&d.join("spool"), "mine");
        place_upload(&mut f, &dest, "a.txt", "1700000000000", true).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("dest/a.txt")).unwrap(), "mine");
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(d.join("dest/a.txt")).unwrap().mtime(), 1_700_000_000);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn free_names_in_both_styles() {
        let d = std::env::temp_dir().join(format!("pcm-ops-free-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "").unwrap();
        std::fs::write(d.join("a copy.txt"), "").unwrap();
        let dir = fsops::open_own_dir(&d).unwrap();
        assert_eq!(free_name(&dir, "a.txt", FreeStyle::Copy).unwrap(), "a copy 2.txt");
        assert_eq!(free_name(&dir, "a.txt", FreeStyle::Number).unwrap(), "a (2).txt");
        assert_eq!(free_name(&dir, "b.txt", FreeStyle::Number).unwrap(), "b.txt");
        let _ = std::fs::remove_dir_all(&d);
    }
}
