//! `/api/cleanup-junk`: list (and with `apply`, move to the trash) the Mac and Windows droppings under a folder:
//! .DS_Store, ._* sidecars, Thumbs.db, __MACOSX and the like.
//!
//! The walk goes by descriptor from the checked folder (no link followed); build folders and denylisted names are not
//! entered, and nothing in them is touched.

use std::ffi::OsString;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::response::Response;
use rustix::fs::FileType;
use serde_json::{json, Map, Value};

use crate::api::search::BUILD_ARTIFACT_DIRS;
use crate::api::trash::move_to_trash;
use crate::api::{ok, JsonBody};
use crate::app::{blocking, App};
use crate::config::{Perm, TRASH_DIR_NAME};
use crate::error::{ApiError, ApiResult};
use crate::fsops;
use crate::security::paths::{open_checked, Want};

static MAX_CLEANUP_JUNK: LazyLock<usize> =
    LazyLock::new(|| std::env::var("PCMANFM_MAX_CLEANUP_JUNK").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(5000));

const JUNK_FILES: &[&str] = &[".ds_store", "thumbs.db", "ehthumbs.db", "desktop.ini", ".localized", ".apdisk", "icon\r"];
const JUNK_DIRS: &[&str] = &["__macosx", ".spotlight-v100", ".trashes", ".fseventsd", ".temporaryitems", ".documentrevisions-v100"];

/// Every junk name is ASCII, so an ASCII-blind compare decides it without a lowercased copy of each name walked.
pub(crate) fn is_junk_name(name: &str, is_dir: bool) -> bool {
    let list = if is_dir { JUNK_DIRS } else { JUNK_FILES };
    list.iter().any(|j| j.eq_ignore_ascii_case(name)) || (!is_dir && name.starts_with("._"))
}

struct Found {
    path: PathBuf,
    name: OsString,
    is_dir: bool,
    size: u64,
    depth: usize,
    error: bool,
}

pub async fn cleanup_junk(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    blocking(move || {
        let body = body.object()?;
        let raw = match body.get("path") {
            None => Some(""),
            Some(v) => v.as_str(),
        };
        let apply = body.get("apply") == Some(&Value::Bool(true));
        app.with_guard(|g| {
            let resolved = g.resolve(raw, Perm::Delete, false)?.path;
            if !resolved.is_dir() {
                return Err(ApiError::bad("not a folder"));
            }
            let mut found: Vec<Found> = Vec::new();
            let deadline = Instant::now() + Duration::from_secs_f64(app.settings.max_walk_seconds.max(0.0));
            let mut truncated = false;
            // A folder waiting its turn holds its parent's descriptor, shared, not its own: one open descriptor per
            // pending folder ran out of descriptors on a folder of thousands of subfolders.
            let root = open_checked(g.folders, &resolved, Want::Dir).ok().map(Arc::new);
            let mut stack: Vec<(Arc<OwnedFd>, Option<OsString>, PathBuf, usize)> = root.into_iter().map(|r| (r, None, resolved.clone(), 0)).collect();
            while let Some((parent, sub, current, depth)) = stack.pop() {
                if truncated {
                    break;
                }
                let fd = match sub {
                    None => parent,
                    Some(n) => match fsops::open_dir(&parent, &n) {
                        Ok(fd) => Arc::new(fd),
                        Err(_) => continue,
                    },
                };
                let Ok(names) = fsops::names(&fd) else { continue };
                for name in names {
                    let text = name.to_string_lossy().into_owned();
                    if text == TRASH_DIR_NAME {
                        continue;
                    }
                    let Ok(st) = fsops::lstat(&fd, &name) else { continue };
                    let kind = fsops::file_type(&st);
                    let is_dir = kind == FileType::Directory;
                    let path = current.join(&name);
                    if is_junk_name(&text, is_dir) && kind != FileType::Symlink {
                        if !g.path_allowed(&path, Perm::Delete) {
                            continue;
                        }
                        // At most a second each, and never past the walk's own deadline: with many junk folders
                        // the sizing alone ran on long after it.
                        let left = deadline.saturating_duration_since(Instant::now()).as_secs_f64().min(1.0);
                        let size = if is_dir { fsops::tree_bytes(fd.as_fd(), &name, left) } else { st.st_size as u64 };
                        found.push(Found { path, name, is_dir, size, depth, error: false });
                    } else if is_dir && !g.denied_name(&text) && !BUILD_ARTIFACT_DIRS.contains(&text.as_str()) {
                        // Build folders are not junk, and nothing inside one is ours to tidy.
                        stack.push((fd.clone(), Some(name.clone()), path, depth + 1));
                    }
                    if found.len() >= *MAX_CLEANUP_JUNK || Instant::now() > deadline {
                        truncated = true;
                        break;
                    }
                }
            }
            let mut removed = 0u64;
            if apply {
                // Deepest first, so nothing is orphaned by its parent going first.
                let mut order: Vec<usize> = (0..found.len()).collect();
                order.sort_by_key(|&i| std::cmp::Reverse(found[i].depth));
                for i in order {
                    let f = &found[i];
                    let parent = f.path.parent().unwrap_or(Path::new("/"));
                    let moved = open_checked(g.folders, parent, Want::Dir).ok().and_then(|dir| move_to_trash(&app, dir.as_fd(), &f.name, &f.path, false).ok());
                    match moved {
                        Some(_) => removed += 1,
                        None => found[i].error = true,
                    }
                }
            }
            let items: Vec<Value> = found
                .iter()
                .map(|f| {
                    let mut o = Map::new();
                    o.insert("path".into(), json!(f.path.to_string_lossy()));
                    o.insert("name".into(), json!(f.name.to_string_lossy()));
                    o.insert("is_dir".into(), json!(f.is_dir));
                    o.insert("size".into(), json!(f.size));
                    o.insert("depth".into(), json!(f.depth));
                    if f.error {
                        o.insert("error".into(), json!("could not be moved to the trash"));
                    }
                    Value::Object(o)
                })
                .collect();
            let bytes: u64 = found.iter().map(|f| f.size).sum();
            Ok(ok(json!({"items": items, "count": found.len(), "bytes": bytes, "removed": removed, "applied": apply, "truncated": truncated})))
        })
    })
    .await
}
