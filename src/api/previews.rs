//! Previews that need no outside renderer: `/api/sqlite-preview`, and clearing the converted-copy caches
//! (`DELETE /api/{thumb,odf,anydoc,heic,video}-cache`).

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use rusqlite::types::ValueRef;
use serde_json::{json, Value};

use crate::api::ok;
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::security::paths::{open_checked, Want};

type Params = Query<HashMap<String, String>>;

/// int(): spaces around, a sign, "_" between digits.
fn py_int(raw: &str) -> Option<i64> {
    let t = raw.trim();
    let d = t.trim_start_matches(['+', '-']);
    if d.is_empty() || d.starts_with('_') || d.ends_with('_') || d.contains("__") || !d.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return None;
    }
    t.replace('_', "").parse().ok()
}

pub async fn sqlite_preview(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    blocking(move || {
        app.with_guard(|g| {
            let r = g.resolve(q.get("path").map(String::as_str), Perm::Read, false)?;
            // A secret database (browser logins, cookies) is not shown row by row.
            g.block_if_secret(&r.path, "SQLite preview")?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_file()) {
                return Err(ApiError::bad("not a file"));
            }
            let limit = py_int(q.get("limit").map(String::as_str).unwrap_or("100")).ok_or_else(|| ApiError::bad("invalid limit"))?.clamp(1, 500);
            let table = q.get("table").cloned().unwrap_or_default();
            let fd = open_checked(g.folders, &r.path, Want::File)?;
            let bad = |e: rusqlite::Error| {
                let msg = match &e {
                    rusqlite::Error::SqliteFailure(_, Some(m)) => m.clone(),
                    other => other.to_string(),
                };
                ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, format!("not a readable SQLite database: {msg}"))
            };
            // The checked descriptor, not the path again; immutable=1 never creates -wal/-shm files beside it.
            let uri = format!("file:/proc/self/fd/{}?mode=ro&immutable=1", fd.as_raw_fd());
            let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let con = rusqlite::Connection::open_with_flags(uri, flags).map_err(bad)?;
            con.busy_timeout(std::time::Duration::from_secs(2)).map_err(bad)?;
            let mut stmt = con.prepare("SELECT name FROM sqlite_master WHERE type IN ('table','view') ORDER BY name LIMIT 200").map_err(bad)?;
            let tables: Vec<String> = stmt.query_map([], |row| row.get::<_, String>(0)).map_err(bad)?.collect::<Result<_, _>>().map_err(bad)?;
            if table.is_empty() {
                return Ok(ok(json!({"tables": tables, "columns": [], "rows": [], "truncated": false})));
            }
            if !tables.contains(&table) {
                return Err(ApiError::new(StatusCode::NOT_FOUND, "no such table"));
            }
            let sql = format!("SELECT * FROM \"{}\" LIMIT ?", table.replace('"', "\"\""));
            let mut stmt = con.prepare(&sql).map_err(bad)?;
            let columns: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
            let n = columns.len();
            let mut rows_out: Vec<Value> = Vec::new();
            let mut rows = stmt.query([limit + 1]).map_err(bad)?;
            while let Some(row) = rows.next().map_err(bad)? {
                let mut cells = Vec::with_capacity(n);
                for i in 0..n {
                    cells.push(match row.get_ref(i).map_err(bad)? {
                        ValueRef::Null => Value::Null,
                        ValueRef::Integer(v) => json!(v),
                        ValueRef::Real(v) => json!(v),
                        ValueRef::Text(t) => match std::str::from_utf8(t) {
                            Ok(s) => json!(cell_text(s)),
                            Err(_) => {
                                return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE,
                                    format!("not a readable SQLite database: Could not decode to UTF-8 column '{}'", columns[i])))
                            }
                        },
                        ValueRef::Blob(b) => json!(format!("<{} bytes>", b.len())),
                    });
                }
                rows_out.push(Value::Array(cells));
            }
            let truncated = rows_out.len() as i64 > limit;
            rows_out.truncate(limit as usize);
            Ok(ok(json!({"tables": tables, "columns": columns, "rows": rows_out, "truncated": truncated})))
        })
    })
    .await
}

/// Caches hold only converted copies: clearing one loses nothing, the next request rebuilds it.
fn clear_cache(app: &App, names: &[&str]) -> Response {
    let mut cleared = 0u64;
    for name in names {
        let dir = app.settings.state_dir.join(name);
        if let Ok(list) = std::fs::read_dir(&dir) {
            for e in list.flatten() {
                // The entry's own type, unfollowed and without a stat per file.
                if e.file_type().is_ok_and(|t| t.is_file()) && std::fs::remove_file(e.path()).is_ok() {
                    cleared += 1;
                }
            }
        }
    }
    ok(json!({"status": "ok", "cleared": cleared}))
}

macro_rules! cache_route {
    ($fn:ident, $($name:expr),+) => {
        pub async fn $fn(State(app): State<Arc<App>>) -> ApiResult<Response> {
            blocking(move || Ok(clear_cache(&app, &[$($name),+]))).await
        }
    };
}

cache_route!(thumb_cache, "thumbs", "video-poster");
cache_route!(odf_cache, "odf-preview");
cache_route!(anydoc_cache, "anydoc-preview");
cache_route!(heic_cache, "heic-preview");
cache_route!(video_cache, "video-preview");

/// A text cell as the preview shows it: the first CELL_CHARS characters and how long it really is. A preview table
/// is for looking, and up to 500 rows of long JSON or page text made answers of hundreds of MB the page then froze on.
const CELL_CHARS: usize = 1000;

fn cell_text(s: &str) -> std::borrow::Cow<'_, str> {
    match s.char_indices().nth(CELL_CHARS) {
        None => std::borrow::Cow::Borrowed(s),
        Some((cut, _)) => std::borrow::Cow::Owned(format!("{}… ({} characters)", &s[..cut], s.chars().count())),
    }
}

#[cfg(test)]
mod cell_tests {
    use super::{cell_text, CELL_CHARS};

    #[test]
    fn long_text_cells_are_cut_at_a_character_boundary() {
        assert_eq!(cell_text("short"), "short");
        let exact = "é".repeat(CELL_CHARS);
        assert_eq!(cell_text(&exact), exact.as_str());
        let long = "é".repeat(CELL_CHARS + 5);
        let shown = cell_text(&long);
        assert!(shown.starts_with(&"é".repeat(CELL_CHARS)));
        assert!(shown.ends_with(&format!("… ({} characters)", CELL_CHARS + 5)));
    }
}
