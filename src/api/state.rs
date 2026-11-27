//! The saved state the page reads when it opens: bookmarks, pinned files, saved searches, the Redact-secrets switch
//! and the trash. Read-only in Milestone 1: the same files the Python edition writes, in its state folder.

use std::path::Path;
use std::sync::Arc;

use axum::extract::State;
use axum::response::Response;
use serde_json::{json, Map, Value};

use crate::api::{ok, py_dumps, JsonBody};
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// A saved list of paths, without those the allowlist no longer reaches (Python's `_state_list`).
pub fn state_list(app: &App, name: &str) -> Vec<String> {
    let folders = app.folders.get();
    match read_json(&app.settings.state_dir.join(name)) {
        Some(Value::Array(items)) => items
            .into_iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s),
                _ => None,
            })
            .filter(|p| folders.match_entry(Path::new(p)).is_some())
            .collect(),
        _ => Vec::new(),
    }
}

pub async fn redact(State(app): State<Arc<App>>) -> ApiResult<Response> {
    blocking(move || Ok(ok(json!({"on": app.redact.on()})))).await
}

pub async fn favorites(State(app): State<Arc<App>>) -> ApiResult<Response> {
    blocking(move || Ok(ok(json!(state_list(&app, "favorites.json"))))).await
}

pub async fn pinned(State(app): State<Arc<App>>) -> ApiResult<Response> {
    blocking(move || Ok(ok(json!(state_list(&app, "pinned-files.json"))))).await
}

/// Bookmarks whose target is gone (moved or deleted outside the app): the side pane greys them.
pub async fn bookmarks_missing(State(app): State<Arc<App>>) -> ApiResult<Response> {
    blocking(move || {
        let gone: Vec<String> = ["favorites.json", "pinned-files.json"]
            .iter()
            .flat_map(|n| state_list(&app, n))
            .filter(|p| std::fs::symlink_metadata(p).is_err())
            .collect();
        // A path both bookmarked and pinned was listed (and stat'ed) twice.
        let mut seen = std::collections::HashSet::new();
        let gone: Vec<String> = gone.into_iter().filter(|p| seen.insert(p.clone())).collect();
        Ok(ok(json!(gone)))
    })
    .await
}

pub async fn saved_searches(State(app): State<Arc<App>>) -> ApiResult<Response> {
    blocking(move || Ok(ok(Value::Array(saved_search_list(&app))))).await
}

/// The same lock files as the Python edition (`state/locks/<name>.lock`, flock), so both can run on one state folder.
pub struct FileLock(std::fs::File);

impl FileLock {
    pub fn new(app: &App, name: &str) -> std::io::Result<FileLock> {
        let dir = app.settings.state_dir.join("locks");
        std::fs::create_dir_all(&dir)?;
        let f = std::fs::OpenOptions::new().create(true).append(true).read(true).open(dir.join(format!("{name}.lock")))?;
        rustix::fs::flock(&f, rustix::fs::FlockOperation::LockExclusive)?;
        Ok(FileLock(f))
    }
}

impl FileLock {
    /// True when somebody (either edition) holds this lock right now: looked at, not waited for.
    pub fn busy(app: &App, name: &str) -> bool {
        let dir = app.settings.state_dir.join("locks");
        let _ = std::fs::create_dir_all(&dir);
        let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).read(true).open(dir.join(format!("{name}.lock"))) else { return false };
        match rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {
                let _ = rustix::fs::flock(&f, rustix::fs::FlockOperation::Unlock);
                false
            }
            Err(_) => true,
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock);
    }
}

/// Replace a state file: a temporary file beside it, then a rename (Python's `_write_state_list`).
/// Through atomic_write: the temporary file is removed when the write or the rename fails (a full disk left one
/// `.favorites.json.*.tmp` behind per failed save), and the data is on disk before the rename.
pub fn write_state_file(app: &App, name: &str, text: &str) -> std::io::Result<()> {
    let dir = crate::fsops::open_own_dir(&app.settings.state_dir)?;
    crate::fsops::atomic_write(std::os::fd::AsFd::as_fd(&dir), std::ffi::OsStr::new(name), text.as_bytes(), 0o644)
}

fn raw_state_list(app: &App, name: &str) -> Vec<Value> {
    match read_json(&app.settings.state_dir.join(name)) {
        Some(Value::Array(items)) => items.into_iter().filter(Value::is_string).collect(),
        _ => Vec::new(),
    }
}

fn put_state_list(app: &App, name: &str, data: Option<Value>) -> ApiResult<Value> {
    let _lock = FileLock::new(app, name)?;
    let current = state_list(app, name);
    let paths: Vec<String> = app.with_guard(|g| -> ApiResult<Vec<String>> {
        match &data {
            Some(Value::Object(o)) if o.contains_key("move") => {
                let mv = o.get("move").and_then(Value::as_object);
                let path = mv.and_then(|m| m.get("path")).and_then(Value::as_str);
                let by = mv.and_then(|m| m.get("by")).and_then(Value::as_i64).filter(|b| *b == 1 || *b == -1);
                let to = mv.and_then(|m| m.get("to")).filter(|t| t.is_i64()).and_then(Value::as_i64);
                let (Some(path), true) = (path, by.is_some() || to.is_some()) else {
                    return Err(ApiError::bad("move needs a path and either by of -1 or 1, or a position to"));
                };
                let mut paths = current.clone();
                if let Some(i) = paths.iter().position(|p| p == path) {
                    let j = match by {
                        Some(b) => i as i64 + b,
                        None => to.unwrap().clamp(0, paths.len() as i64 - 1),
                    };
                    if 0 <= j && (j as usize) < paths.len() {
                        let p = paths.remove(i);
                        paths.insert(j as usize, p);
                    }
                }
                Ok(paths)
            }
            Some(Value::Object(o)) => {
                let list = |k: &str| -> Option<Vec<String>> {
                    match o.get(k) {
                        None | Some(Value::Null) => Some(vec![]),
                        Some(Value::Array(a)) => a.iter().map(|v| v.as_str().map(str::to_string)).collect(),
                        Some(v) if !crate::api::truthy(Some(v)) => Some(vec![]),
                        _ => None,
                    }
                };
                let (Some(add), Some(remove)) = (list("add"), list("remove")) else {
                    return Err(ApiError::bad("add and remove must be lists of paths"));
                };
                // remove is resolved name by name too (links followed): uncapped, one request could ask for millions.
                if add.len() > 500 || remove.len() > 500 {
                    return Err(ApiError::bad("add and remove must be lists of paths"));
                }
                let mut gone: std::collections::HashSet<String> = remove.iter().cloned().collect();
                for raw in &remove {
                    if let Ok(r) = g.resolve(Some(raw), Perm::Read, true) {
                        gone.insert(r.path.to_string_lossy().into_owned());
                    }
                }
                let mut paths: Vec<String> = current.iter().filter(|p| !gone.contains(*p)).cloned().collect();
                for raw in &add {
                    let r = g.resolve(Some(raw), Perm::Read, false)?.path.to_string_lossy().into_owned();
                    if !paths.contains(&r) {
                        paths.push(r);
                    }
                }
                Ok(paths)
            }
            Some(Value::Array(items)) if items.len() <= 500 => {
                let saved = raw_state_list(app, name);
                let mut paths = Vec::new();
                for raw in items {
                    let r = match g.resolve(raw.as_str(), Perm::Read, false) {
                        Ok(r) => r.path.to_string_lossy().into_owned(),
                        // A stale entry is dropped: it must not make every later save fail.
                        Err(_) if !raw.is_string() || saved.contains(raw) => continue,
                        Err(e) => return Err(e),
                    };
                    if !paths.contains(&r) {
                        paths.push(r);
                    }
                }
                Ok(paths)
            }
            _ => Err(ApiError::bad("expected a JSON list of paths")),
        }
    })?;
    write_state_file(app, name, &py_dumps(&json!(paths)))?;
    Ok(json!(paths))
}

pub async fn favorites_put(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    blocking(move || Ok(ok(put_state_list(&app, "favorites.json", body.0)?))).await
}

pub async fn pinned_put(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    blocking(move || Ok(ok(put_state_list(&app, "pinned-files.json", body.0)?))).await
}

/// A bookmarked file or folder was renamed or moved (`new`), or deleted (None): the bookmark follows it or goes.
/// Returns, per state file, the bookmarks that went, so a trash item can bring them back when it is restored.
pub fn state_paths_changed(app: &App, old: &str, new: Option<&str>) -> Map<String, Value> {
    let mut dropped = Map::new();
    for name in ["favorites.json", "pinned-files.json"] {
        if !app.settings.state_dir.join(name).exists() {
            continue;
        }
        let Ok(_lock) = FileLock::new(app, name) else { continue };
        let mut changed = false;
        let mut out = Vec::new();
        for p in state_list(app, name) {
            if p == old || p.starts_with(&format!("{old}/")) {
                changed = true;
                match new {
                    Some(n) => out.push(format!("{n}{}", &p[old.len()..])),
                    None => dropped.entry(name).or_insert_with(|| json!([])).as_array_mut().unwrap().push(json!(p)),
                }
            } else {
                out.push(p);
            }
        }
        if changed {
            let _ = write_state_file(app, name, &py_dumps(&json!(out)));
        }
    }
    dropped
}

/// A trash item came back (to `new`; it was deleted from `old`): the bookmarks its delete dropped come back too,
/// pointing at where it is now, at the end of their lists.
pub fn state_paths_restored(app: &App, dropped: &Map<String, Value>, old: &str, new: &str) {
    for name in ["favorites.json", "pinned-files.json"] {
        let Some(list) = dropped.get(name).and_then(Value::as_array) else { continue };
        let Ok(_lock) = FileLock::new(app, name) else { continue };
        let mut out = state_list(app, name);
        for p in list.iter().filter_map(Value::as_str) {
            let Some(rest) = p.strip_prefix(old).filter(|r| r.is_empty() || r.starts_with('/')) else { continue };
            let back = format!("{new}{rest}");
            if !out.contains(&back) {
                out.push(back);
            }
        }
        let _ = write_state_file(app, name, &py_dumps(&json!(out)));
    }
}

pub async fn redact_put(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let body = body.object()?;
    let Some(Value::Bool(on)) = body.get("on") else {
        return Err(ApiError::bad("on must be true or false"));
    };
    let on = *on;
    blocking(move || {
        let dir = crate::fsops::open_own_dir(&app.settings.state_dir)?;
        crate::fsops::atomic_write(std::os::fd::AsFd::as_fd(&dir), std::ffi::OsStr::new("redact.json"),
                                   py_dumps(&json!({"on": on})).as_bytes(), 0o644)?;
        Ok(ok(json!({"on": app.redact.on()})))
    })
    .await
}

const MAX_SAVED_SEARCHES: usize = 200;

fn saved_search_list(app: &App) -> Vec<Value> {
    match read_json(&app.settings.state_dir.join("saved-searches.json")) {
        Some(Value::Array(items)) => items
            .into_iter()
            .filter(|s| s.get("name").is_some_and(Value::is_string) && s.get("params").is_some_and(Value::is_object))
            .collect(),
        _ => Vec::new(),
    }
}

/// {"add": {"name", "params"}} saves (replacing one of the same name); {"remove": "name"} forgets.
pub async fn saved_searches_put(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let Some(Value::Object(data)) = body.0 else { return Err(ApiError::bad("expected an object")) };
    blocking(move || {
        let _lock = FileLock::new(&app, "saved-searches.json")?;
        let mut items = saved_search_list(&app);
        if let Some(Value::String(remove)) = data.get("remove") {
            items.retain(|s| s["name"].as_str() != Some(remove));
        }
        if let Some(add) = data.get("add").filter(|v| !v.is_null()) {
            let name = add.get("name").and_then(Value::as_str).map(str::trim);
            let params = add.get("params").filter(|p| p.is_object());
            let good = matches!(name, Some(n) if !n.is_empty() && n.chars().count() <= 80)
                && params.is_some_and(|p| py_dumps(p).chars().count() <= 8192);
            if !good {
                return Err(ApiError::bad("add needs a name and params"));
            }
            let name = name.unwrap().to_string();
            items.retain(|s| s["name"].as_str() != Some(&name));
            items.push(json!({"name": name, "params": params.unwrap()}));
        }
        if items.len() > MAX_SAVED_SEARCHES {
            return Err(ApiError::bad("too many saved searches"));
        }
        write_state_file(&app, "saved-searches.json", &py_dumps(&Value::Array(items.clone())))?;
        Ok(ok(Value::Array(items)))
    })
    .await
}
