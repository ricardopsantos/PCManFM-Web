//! The trash: one folder for the whole app (`<state>/.pcmanfm-web-trash`, or under PCMANFM_TRASH_DIR), one slot per
//! deleted item: `<slot>/meta.json` says what it was and where it came from, `<slot>/item` is the item itself. The same
//! layout as the Python edition, so either edition restores what the other deleted.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::api::ops::{free_name, open_parent, FreeStyle};
use crate::api::{ok, py_dumps, truthy, JsonBody};
use crate::app::{blocking, App};
use crate::config::{Perm, TRASH_DIR_NAME};
use crate::error::{ApiError, ApiResult};
use crate::fsops;

static TRASH_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{14}-[0-9a-f]{8}$").unwrap());

/// A delete pays this at most per folder for the size the trash list shows (then a lower bound).
const TRASH_SIZE_SECONDS: f64 = 0.25;

pub fn trash_root(app: &App) -> PathBuf {
    app.settings.trash_parent.join(TRASH_DIR_NAME)
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn num(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(0.0)
}

/// Move `name` (in the folder `dir`, at `path`) into a new trash slot; returns the slot's id.
pub fn move_to_trash(app: &App, dir: BorrowedFd, name: &OsStr, path: &Path, backup: bool) -> ApiResult<String> {
    into_trash(app, dir, name, path, backup, false)
}

/// The trash gets the file's current content while the file stays where it is (the caller is about to replace it,
/// and the name must never be missing in between): a hard link where the disk allows it, else a copy.
pub fn keep_in_trash(app: &App, dir: BorrowedFd, name: &OsStr, path: &Path) -> ApiResult<String> {
    into_trash(app, dir, name, path, true, true)
}

fn keep_in_slot(dir: BorrowedFd, name: &OsStr, slot: BorrowedFd) -> std::io::Result<()> {
    use rustix::fs::{AtFlags, Mode, OFlags};
    if rustix::fs::linkat(dir, name, slot, "item", AtFlags::empty()).is_ok() {
        return Ok(());
    }
    let src = rustix::fs::openat(dir, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
    let st = rustix::fs::fstat(&src)?;
    // Copied under a temporary name and renamed to `item` only when whole: `item` is what marks a slot as a real trash
    // item, and a copy cut short (a full disk) left a truncated "backup" that a restore then put back as the original.
    let tmp = fsops::temp_name(".item-");
    let done = (|| -> std::io::Result<()> {
        let dst = rustix::fs::openat(slot, &tmp, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::from_raw_mode(st.st_mode & 0o7777))?;
        let (mut r, mut w) = (std::fs::File::from(src), std::fs::File::from(dst));
        std::io::copy(&mut r, &mut w)?;
        let ts = |s: i64, n: u64| rustix::fs::Timespec { tv_sec: s, tv_nsec: n as _ };
        rustix::fs::futimens(&w, &rustix::fs::Timestamps { last_access: ts(st.st_atime, st.st_atime_nsec as u64), last_modification: ts(st.st_mtime, st.st_mtime_nsec as u64) })?;
        fsops::rename_noreplace(slot, &tmp, slot, OsStr::new("item"))
    })();
    if done.is_err() {
        let _ = rustix::fs::unlinkat(slot, &tmp, AtFlags::empty());
    }
    done
}

fn into_trash(app: &App, dir: BorrowedFd, name: &OsStr, path: &Path, backup: bool, keep: bool) -> ApiResult<String> {
    let root = trash_root(app);
    let root_fd = fsops::open_own_dir(&root)?;
    // Without /dev/urandom a delete failed outright; random_hex() falls back to the clock.
    let tid = format!("{}-{}", chrono::Local::now().format("%Y%m%d%H%M%S"), fsops::random_hex(4));
    rustix::fs::mkdirat(&root_fd, tid.as_str(), rustix::fs::Mode::from_raw_mode(0o777))?;
    let slot = fsops::open_dir(&root_fd, OsStr::new(&tid))?;
    let mut meta = Map::new();
    meta.insert("id".into(), json!(tid));
    meta.insert("name".into(), json!(name.to_string_lossy()));
    meta.insert("original_path".into(), json!(path.to_string_lossy()));
    meta.insert("deleted_at".into(), json!(now()));
    meta.insert("is_dir".into(), json!(fsops::is_real_dir(dir, name)));
    meta.insert("size".into(), json!(fsops::tree_bytes(dir, name, TRASH_SIZE_SECONDS)));
    if backup {
        meta.insert("backup".into(), json!(true));
    }
    let done = fsops::atomic_write(slot.as_fd(), OsStr::new("meta.json"), py_dumps(&Value::Object(meta)).as_bytes(), 0o644)
        .and_then(|_| if keep { keep_in_slot(dir, name, slot.as_fd()) } else { fsops::move_item(dir, name, path, slot.as_fd(), OsStr::new("item"), false) });
    if let Err(e) = done {
        // `item` exists only when the whole item arrived; anything less is not a trash item.
        if !fsops::lexists(&slot, OsStr::new("item")) {
            let _ = fsops::remove(root_fd.as_fd(), OsStr::new(&tid));
        }
        return Err(e.into());
    }
    Ok(tid)
}

pub struct TrashItem {
    pub meta: Map<String, Value>,
    pub slot: PathBuf,
}

/// The bookmarks (favorites, pinned files) that went when this item was deleted, kept with it for its restore.
pub fn note_bookmarks(app: &App, tid: &str, dropped: Map<String, Value>) {
    if dropped.is_empty() {
        return;
    }
    let slot = trash_root(app).join(tid);
    let Some(mut meta) = read_meta(&slot) else { return };
    meta.insert("bookmarks".into(), Value::Object(dropped));
    if let Ok(fd) = fsops::open_own_dir(&slot) {
        let _ = fsops::atomic_write(fd.as_fd(), OsStr::new("meta.json"), py_dumps(&Value::Object(meta)).as_bytes(), 0o644);
    }
}

fn read_meta(slot: &Path) -> Option<Map<String, Value>> {
    match serde_json::from_str(&std::fs::read_to_string(slot.join("meta.json")).ok()?).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// Take a just-made slot away again (a replace that failed after its backup was kept).
pub fn drop_slot(app: &App, id: &str) {
    remove_slot(&trash_root(app).join(id));
}

fn remove_slot(slot: &Path) {
    let _ = try_remove_slot(slot);
}

/// remove_slot that says whether the slot is gone: a purge reports what it really removed, not what it tried.
/// A slot another request removed first counts as not removed here (that request counted it).
fn try_remove_slot(slot: &Path) -> std::io::Result<()> {
    let (Some(parent), Some(name)) = (slot.parent(), slot.file_name()) else {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    };
    let d = fsops::open_own_dir(parent)?;
    fsops::remove(d.as_fd(), name)
}

/// Earlier versions kept a trash folder inside each allowlisted folder: what they still hold moves to the app's trash.
fn adopt_legacy_trash(app: &App) {
    let root = trash_root(app);
    for e in app.folders.get().entries.iter() {
        let legacy = e.path.join(TRASH_DIR_NAME);
        if legacy == root || !std::fs::symlink_metadata(&legacy).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let (Ok(from), Ok(parent)) = (fsops::open_own_dir(&legacy), rustix::fs::open(&e.path, rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC, rustix::fs::Mode::empty())) else {
            continue;
        };
        let Ok(to) = fsops::open_own_dir(&root) else { return };
        for n in fsops::names(&from).unwrap_or_default() {
            if TRASH_ID.is_match(&n.to_string_lossy()) && !fsops::lexists(&to, &n) {
                let _ = fsops::move_item(from.as_fd(), &n, &legacy.join(&n), to.as_fd(), &n, false);
            }
        }
        // Only when empty: anything unrecognised stays where it is.
        let _ = rustix::fs::unlinkat(&parent, TRASH_DIR_NAME, rustix::fs::AtFlags::REMOVEDIR);
    }
}

pub fn trash_items(app: &App, prune: bool) -> Vec<TrashItem> {
    trash_items_pruned(app, prune).0
}

/// Removes the slots past retention; returns how many went.
pub fn prune_expired(app: &App) -> usize {
    trash_items_pruned(app, true).1
}

fn trash_items_pruned(app: &App, prune: bool) -> (Vec<TrashItem>, usize) {
    let cutoff = now() - app.settings.trash_days * 86400.0;
    adopt_legacy_trash(app);
    let root = trash_root(app);
    let mut items = Vec::new();
    let mut pruned = 0;
    if let Ok(slots) = std::fs::read_dir(&root) {
        for slot in slots.flatten() {
            let slot = slot.path();
            let Some(meta) = read_meta(&slot) else { continue };
            if prune && num(meta.get("deleted_at")) < cutoff {
                if try_remove_slot(&slot).is_ok() {
                    pruned += 1;
                }
                continue;
            }
            items.push(TrashItem { meta, slot });
        }
    }
    items.sort_by(|a, b| num(b.meta.get("deleted_at")).total_cmp(&num(a.meta.get("deleted_at"))));
    (items, pruned)
}

fn trash_item(app: &App, tid: Option<&str>) -> ApiResult<TrashItem> {
    let Some(tid) = tid.filter(|t| TRASH_ID.is_match(t)) else {
        return Err(ApiError::bad("invalid trash id"));
    };
    // The id names its slot (and the pattern keeps it a plain name): read that one alone.
    let slot = trash_root(app).join(tid);
    if let Some(meta) = read_meta(&slot) {
        if meta.get("id").and_then(Value::as_str) == Some(tid) {
            return Ok(TrashItem { meta, slot });
        }
    }
    trash_items(app, false)
        .into_iter()
        .find(|m| m.meta.get("id").and_then(Value::as_str) == Some(tid))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such trash item"))
}

pub async fn list(State(app): State<Arc<App>>) -> ApiResult<Response> {
    blocking(move || {
        let items: Vec<Value> = trash_items(&app, true).into_iter().map(|m| Value::Object(m.meta)).collect();
        let total: f64 = items.iter().map(|m| num(m.get("size"))).sum();
        Ok(ok(json!({"items": items, "retention_days": app.settings.trash_days, "total_bytes": total as u64})))
    })
    .await
}

pub async fn restore(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let body = body.object()?;
    blocking(move || {
        let item = trash_item(&app, body.get("id").and_then(Value::as_str))?;
        let backup = truthy(item.meta.get("backup"));
        let target = app.with_guard(|g| -> ApiResult<PathBuf> {
            let target = if truthy(body.get("dest")) {
                // "Restore to…": another folder, for an item whose own folder is gone (or that is wanted elsewhere).
                let dest = g.resolve(body.get("dest").and_then(Value::as_str), Perm::Write, false)?.path;
                if !dest.is_dir() {
                    return Err(ApiError::bad("not a folder"));
                }
                let name = g.valid_name(item.meta.get("name"))?;
                let dfd = crate::security::paths::open_checked(g.folders, &dest, crate::security::paths::Want::Dir)?;
                let target = dest.join(free_name(&dfd, &name, FreeStyle::Number)?);
                g.resolve(Some(&target.to_string_lossy()), Perm::Write, true)?;
                target
            } else {
                let mut target = g.resolve(item.meta.get("original_path").and_then(Value::as_str), Perm::Write, true)?.path;
                if std::fs::symlink_metadata(&target).is_ok() {
                    if !backup {
                        return Err(ApiError::new(StatusCode::CONFLICT, "something already exists at the original location"));
                    }
                    // The original of a re-encoded photo: the new one has its name now, so this comes back beside it.
                    let parent = target.parent().unwrap_or(Path::new("/")).to_path_buf();
                    let pfd = crate::security::paths::open_checked(g.folders, &parent, crate::security::paths::Want::Dir)?;
                    let name = target.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    target = parent.join(free_name(&pfd, &name, FreeStyle::Number)?);
                }
                if !target.parent().is_some_and(Path::is_dir) {
                    return Err(ApiError::new(StatusCode::CONFLICT, "the original folder no longer exists; use Restore to… to pick another"));
                }
                target
            };
            g.require_target_writable(&target)?;
            Ok(target)
        })?;
        let (dir, name) = app.with_guard(|g| open_parent(g, &target))?;
        let slot = fsops::open_own_dir(&item.slot)?;
        fsops::move_item(slot.as_fd(), OsStr::new("item"), &item.slot.join("item"), dir.as_fd(), &name, false)?;
        remove_slot(&item.slot);
        if let (Some(Value::Object(marks)), Some(old)) = (item.meta.get("bookmarks"), item.meta.get("original_path").and_then(Value::as_str)) {
            crate::api::state::state_paths_restored(&app, marks, old, &target.to_string_lossy());
        }
        Ok(ok(json!({"status": "ok", "path": target.to_string_lossy()})))
    })
    .await
}

pub async fn purge(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    blocking(move || {
        let tid = q.get("id").filter(|t| !t.is_empty());
        let items = match tid {
            Some(t) => vec![trash_item(&app, Some(t))?],
            None => trash_items(&app, false),
        };
        let folders = app.folders.get();
        let (mut purged, mut kept, mut failed) = (0, 0, 0);
        for item in items {
            let entry = item.meta.get("original_path").and_then(Value::as_str).and_then(|p| folders.match_entry(Path::new(p)));
            // Whoever may write there made the backup of a rotated photo and may clear it away without delete.
            let allowed = entry.is_some_and(|e| e.delete || (truthy(item.meta.get("backup")) && e.write));
            if !allowed {
                if tid.is_some() {
                    return Err(ApiError::refused("delete is not permitted for this item"));
                }
                // Kept, and counted, so the page can say why the trash can is not empty afterwards.
                kept += 1;
                continue;
            }
            match try_remove_slot(&item.slot) {
                Ok(()) => purged += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if tid.is_some() {
                        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such trash item"));
                    }
                }
                Err(e) => {
                    if tid.is_some() {
                        return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("could not delete it: {e}")));
                    }
                    failed += 1;
                }
            }
        }
        Ok(ok(json!({"status": "ok", "purged": purged, "kept": kept, "failed": failed})))
    })
    .await
}
