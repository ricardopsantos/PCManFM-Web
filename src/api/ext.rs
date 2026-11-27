//! The edit grant for WebMacDown (R194): `/api/ext/tokens` (GET, POST, DELETE), `/api/ext/ping`, `/api/ext/read`,
//! `/api/ext/write`.
//!
//! WebMacDown, another app behind the same login, reads and saves text files here for the visitor. The visitor makes
//! a token and pastes it into WebMacDown; only its SHA-256 is kept (`state/ext-tokens.json`, the Python edition's
//! file and lock), with an expiry and a revoked flag. Making, listing and cancelling tokens needs the login proxy's
//! Remote-User header, which WebMacDown never sends, so it cannot make tokens for itself.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::api::state::FileLock;
use crate::api::{ok, py_dumps, truthy, JsonBody};
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};

const TOKENS_FILE: &str = "ext-tokens.json";

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// `n` hex digits from /dev/urandom, or an error. A token is a credential: when the random source could not be
/// read the bytes stayed zero, and every token made was the same guessable "000…" string.
fn hex(n: usize) -> ApiResult<String> {
    let mut b = vec![0u8; n.div_ceil(2)];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "no random source to make a token with"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect::<String>()[..n].to_string())
}

fn sha_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn load(app: &App) -> Map<String, Value> {
    match std::fs::read(app.settings.state_dir.join(TOKENS_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
        Some(Value::Object(o)) => o,
        _ => Map::new(),
    }
}

pub(crate) fn store(app: &App, tokens: &Map<String, Value>) -> ApiResult<()> {
    // 0600 from the moment it exists: written 0644 and then narrowed, the token list was readable by others between.
    let dir = crate::fsops::open_own_dir(&app.settings.state_dir)?;
    crate::fsops::atomic_write(std::os::fd::AsFd::as_fd(&dir), std::ffi::OsStr::new(TOKENS_FILE),
                               py_dumps(&Value::Object(tokens.clone())).as_bytes(), 0o600)?;
    Ok(())
}

fn num(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(0.0)
}

fn login(headers: &HeaderMap) -> ApiResult<()> {
    if headers.get("Remote-User").is_none_or(|v| v.is_empty()) {
        return Err(ApiError::refused("token management needs a signed-in visitor"));
    }
    Ok(())
}

/// Constant-time comparison of two hex digests.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Refuse unless the request carries a live token that allows `need`; fail closed on anything else.
fn bearer(app: &App, headers: &HeaderMap, need: Perm) -> ApiResult<Map<String, Value>> {
    let auth = headers.get("Authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
    let token = if auth.len() >= 7 && auth.is_char_boundary(7) && auth[..7].eq_ignore_ascii_case("bearer ") { auth[7..].trim() } else { "" };
    let unauthorized = |m: &str| ApiError::new(StatusCode::UNAUTHORIZED, m);
    if token.is_empty() {
        return Err(unauthorized("a token is required"));
    }
    let (digest, t) = (sha_hex(token), now());
    for entry in load(app).values() {
        let Some(e) = entry.as_object() else { continue };
        if same(e.get("hash").and_then(Value::as_str).unwrap_or(""), &digest) {
            if truthy(e.get("revoked")) || num(e.get("expires")) <= t {
                return Err(unauthorized("the token is expired or cancelled"));
            }
            if need == Perm::Write && e.get("scope").and_then(Value::as_str) != Some("write") {
                return Err(ApiError::refused("this token can only read"));
            }
            return Ok(e.clone());
        }
    }
    Err(unauthorized("unknown token"))
}

/// A token tied to a folder reaches only files at or below it. R474: the check follows links, as the read and write
/// it guards do.
fn in_scope(app: &App, entry: &Map<String, Value>, raw: Option<&str>) -> ApiResult<()> {
    let Some(folder) = entry.get("folder").and_then(Value::as_str).filter(|f| !f.is_empty()) else { return Ok(()) };
    let r = app.with_guard(|g| g.resolve(raw, Perm::Read, false))?;
    if !r.path.starts_with(Path::new(folder)) {
        return Err(ApiError::refused(format!("this token is limited to {folder}")));
    }
    Ok(())
}

pub async fn tokens(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult<Response> {
    blocking(move || {
        login(&headers)?;
        let _lock = FileLock::new(&app, "ext-tokens")?;
        let t = now();
        let mut list: Vec<(String, Map<String, Value>)> =
            load(&app).into_iter().filter_map(|(k, v)| v.as_object().cloned().map(|o| (k, o))).collect();
        list.sort_by(|a, b| num(a.1.get("created")).partial_cmp(&num(b.1.get("created"))).unwrap_or(std::cmp::Ordering::Equal));
        let out: Vec<Value> = list
            .iter()
            .filter(|(_, e)| !truthy(e.get("revoked")) && num(e.get("expires")) > t)
            .map(|(id, e)| json!({"id": id, "created": e.get("created"), "expires": e.get("expires"),
                                  "scope": e.get("scope").cloned().unwrap_or(json!("read")), "folder": e.get("folder")}))
            .collect();
        Ok(ok(json!({"tokens": out})))
    })
    .await
}

pub async fn tokens_post(State(app): State<Arc<App>>, headers: HeaderMap, body: JsonBody) -> ApiResult<Response> {
    blocking(move || {
        login(&headers)?;
        let _lock = FileLock::new(&app, "ext-tokens")?;
        let mut tokens = load(&app);
        let body = match body.0 {
            Some(Value::Object(o)) => o,
            _ => Map::new(),
        };
        let ttl = match body.get("ttl").and_then(Value::as_str) {
            Some("24h") => 24.0 * 3600.0,
            Some("30d") => 30.0 * 24.0 * 3600.0,
            _ => return Err(ApiError::bad("ttl must be 24h or 30d")),
        };
        let scope = match body.get("scope").and_then(Value::as_str) {
            Some(s @ ("read" | "write")) => s.to_string(),
            _ => return Err(ApiError::bad("scope must be read or write")),
        };
        let mut folder = None;
        if truthy(body.get("folder")) {
            // A token tied to one folder: it can only reach files at or below it (the allowlist still applies on top).
            let where_ = app.with_guard(|g| g.resolve(body.get("folder").and_then(Value::as_str), Perm::Read, false))?;
            if !where_.path.is_dir() {
                return Err(ApiError::bad("folder must be a folder"));
            }
            folder = Some(where_.path.to_string_lossy().into_owned());
        }
        let (token, t) = (hex(64)?, now());
        // Ended and cancelled tokens are of no use; keep them a day (a late "cancelled" answer), then drop them.
        tokens.retain(|_, e| {
            let revoked_at = if truthy(e.get("revoked")) { num(e.get("revoked_at")) } else { 0.0 };
            revoked_at.max(num(e.get("expires"))) > t - 86400.0
        });
        let tid = hex(12)?;
        let mut entry = json!({"hash": sha_hex(&token), "created": t, "expires": t + ttl, "scope": scope, "revoked": false});
        if let Some(f) = &folder {
            entry["folder"] = json!(f);
        }
        tokens.insert(tid.clone(), entry);
        store(&app, &tokens)?;
        Ok(ok(json!({"id": tid, "token": token, "created": t, "expires": t + ttl, "scope": scope, "folder": folder})))
    })
    .await
}

pub async fn token_revoke(State(app): State<Arc<App>>, headers: HeaderMap, UrlPath(tid): UrlPath<String>) -> ApiResult<Response> {
    blocking(move || {
        login(&headers)?;
        let _lock = FileLock::new(&app, "ext-tokens")?;
        let mut tokens = load(&app);
        let Some(Value::Object(e)) = tokens.get_mut(&tid) else {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "no such token"));
        };
        e.insert("revoked".into(), json!(true));
        e.insert("revoked_at".into(), json!(now()));
        store(&app, &tokens)?;
        Ok(ok(json!({"status": "ok"})))
    })
    .await
}

/// Lets WebMacDown check a pasted token and learn when it ends.
pub async fn ping(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult<Response> {
    blocking(move || {
        let e = bearer(&app, &headers, Perm::Read)?;
        Ok(ok(json!({"status": "ok", "expires": e.get("expires"), "scope": e.get("scope").cloned().unwrap_or(json!("read")), "folder": e.get("folder")})))
    })
    .await
}

pub async fn read(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    let (a, q2) = (app.clone(), q.clone());
    blocking(move || {
        let e = bearer(&a, &headers, Perm::Read)?;
        in_scope(&a, &e, Some(q2.get("path").map(String::as_str).unwrap_or("")))
    })
    .await?;
    let resp = crate::api::reads::read(State(app), Query(q)).await?;
    if resp.status() != StatusCode::OK {
        return Ok(resp);
    }
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "could not read the file"))?;
    let data: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    // Saving back a cut-off or lossily decoded file would damage it, so those are not offered for editing.
    if truthy(data.get("truncated")) {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "the file is too large to edit here"));
    }
    if truthy(data.get("lossy")) || data.get("encoding").and_then(Value::as_str) != Some("utf-8") {
        return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "only UTF-8 text can be edited here"));
    }
    Ok(ok(json!({"path": data["path"], "content": data["content"], "mtime": data["mtime"]})))
}

pub async fn write(State(app): State<Arc<App>>, headers: HeaderMap, body: JsonBody) -> ApiResult<Response> {
    let a = app.clone();
    let body = blocking(move || {
        let e = bearer(&a, &headers, Perm::Write)?;
        let body = body.object()?;
        let path = match body.get("path") {
            None => Some(""),
            Some(v) => v.as_str(),
        };
        in_scope(&a, &e, path)?;
        if body.get("expected_mtime").is_none_or(Value::is_null) {
            return Err(ApiError::bad("expected_mtime is required"));
        }
        if truthy(body.get("create")) {
            return Err(ApiError::bad("creating files is not available here"));
        }
        let r = a.with_guard(|g| g.resolve(path, Perm::Write, false))?;
        if !r.path.is_file() {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "the file no longer exists"));
        }
        Ok(body)
    })
    .await?;
    crate::api::ops::write(State(app), JsonBody(Some(Value::Object(body)))).await
}
