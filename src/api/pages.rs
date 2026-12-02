//! The page, its icons and the small read-only answers the page asks for first.

use std::io::Read;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::extract::{Path as UrlPath, Request, State};
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::api::ok;
use crate::app::{blocking, App};
use crate::config::{COMPAT_VERSION, VERSION};
use crate::error::{ApiError, ApiResult};
use crate::security::guards::request_host;

pub(crate) const FEATURE_NAMES: &[&str] = &["encrypt", "webmacdown", "office", "anydoc", "unar", "video", "heic", "exif"];
const ICON_FILES: &[&str] = &["icon-180.png", "icon-192.png", "icon-512.png", "icon-maskable-512.png"];

/// secrets.token_urlsafe(16): 16 random bytes, URL-safe base64 without padding.
pub(crate) fn token_urlsafe(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).expect("random bytes");
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let v = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..=chunk.len() {
            out.push(ABC[(v >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// index.html, read again only when its modification time or size changes: every page load read the whole file from
/// disk (a stat is enough to notice a deploy or an edit).
pub(crate) fn page_text(file: &std::path::Path) -> ApiResult<String> {
    use std::sync::{LazyLock, Mutex};
    type Key = (std::path::PathBuf, std::time::SystemTime, u64);
    static PAGE: LazyLock<Mutex<Option<(Key, Arc<String>)>>> = LazyLock::new(Default::default);
    let meta = std::fs::metadata(file)?;
    let key: Key = (file.to_path_buf(), meta.modified()?, meta.len());
    if let Some((k, text)) = PAGE.lock().unwrap().as_ref() {
        if *k == key {
            return Ok(text.as_ref().clone());
        }
    }
    let text = Arc::new(std::fs::read_to_string(file)?);
    *PAGE.lock().unwrap() = Some((key, text.clone()));
    Ok(text.as_ref().clone())
}

pub async fn index(State(app): State<Arc<App>>, req: Request) -> ApiResult<Response> {
    let file = app.settings.frontend_dir.join("index.html");
    let html = blocking(move || page_text(&file)).await?;
    // The page's one inline script gets a per-request nonce, so the CSP needs no script-src 'unsafe-inline'.
    let nonce = token_urlsafe(16);
    let html = html.replacen("<script>", &format!("<script nonce=\"{nonce}\">"), 1);
    // R479: the page probes and links WebMacDown on the port the CSP allows, not a fixed 9561.
    let html = html.replacen(
        "<meta name=\"webmacdown-port\" content=\"9561\">",
        &format!("<meta name=\"webmacdown-port\" content=\"{}\">", app.settings.webmacdown_port),
        1,
    );
    let host = request_host(&req, "");
    // The page asks WebMacDown (same host, its own port) which files it can edit.
    let wmd = if host.ends_with(']') {
        String::new()
    } else {
        let name = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(&host);
        format!("https://{name}:{}", app.settings.webmacdown_port)
    };
    let csp = format!(
        "default-src 'self'; connect-src 'self' {wmd}; img-src 'self' data: blob:; media-src 'self' blob:; \
         style-src 'self' 'unsafe-inline'; script-src 'self' 'nonce-{nonce}'; \
         frame-src 'self'; frame-ancestors 'self'; base-uri 'none'; form-action 'self'"
    );
    let mut resp = ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response();
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(header::CONTENT_SECURITY_POLICY, csp.parse().map_err(|_| ApiError::bad("bad host"))?);
    Ok(resp)
}

pub async fn health() -> Response {
    ok(json!({"status": "ok"}))
}

/// Lets a phone add the app to its home screen with a real icon. The Python edition's json.dumps() text, as written.
const MANIFEST: &str = concat!(
    r##"{"name": "PCManFM-Web", "short_name": "Files", "start_url": "/", "scope": "/", "display": "standalone", "##,
    r##""background_color": "#2b2d31", "theme_color": "#2b2d31", "icons": ["##,
    r##"{"src": "/icons/icon-192.png", "sizes": "192x192", "type": "image/png"}, "##,
    r##"{"src": "/icons/icon-512.png", "sizes": "512x512", "type": "image/png"}, "##,
    r##"{"src": "/icons/icon-maskable-512.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable"}]}"##,
);

pub async fn manifest() -> Response {
    ([(header::CONTENT_TYPE, "application/manifest+json")], MANIFEST).into_response()
}

pub async fn icon(State(app): State<Arc<App>>, UrlPath(name): UrlPath<String>, headers: axum::http::HeaderMap) -> ApiResult<Response> {
    if !ICON_FILES.contains(&name.as_str()) {
        return Err(ApiError::new(axum::http::StatusCode::NOT_FOUND, "not found"));
    }
    let file = app.settings.frontend_dir.join("icons").join(&name);
    // The app's own files, not a user's: opened by path.
    let opened = blocking(move || {
        let fd = rustix::fs::open(&file, rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC, rustix::fs::Mode::empty())?;
        crate::api::files::Opened::new(fd, file, "image/png".into())
    })
    .await?;
    crate::api::files::send_file(opened, &headers, false, 86400, false).await
}

fn mtime_secs(p: &std::path::Path) -> Option<u64> {
    std::fs::metadata(p).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// Changes whenever the page or the server binary does, so an open tab can tell it runs an older copy.
fn build_id(app: &App) -> String {
    let page = mtime_secs(&app.settings.frontend_dir.join("index.html"));
    let exe = std::env::current_exe().ok().and_then(|e| mtime_secs(&e));
    match (page, exe) {
        (Some(p), Some(e)) => format!("{VERSION}-{p}-{e}"),
        _ => VERSION.to_string(),
    }
}

/// features.yml: name -> Some(bool) or None (auto). A missing or unreadable file means every feature is auto; R465:
/// webmacdown is off unless the file says true. The file is flat `name: value` lines (YAML 1.1 booleans).
fn feature_switches(app: &App) -> std::collections::HashMap<&'static str, Option<bool>> {
    let mut out: std::collections::HashMap<&'static str, Option<bool>> = FEATURE_NAMES.iter().map(|n| (*n, None)).collect();
    out.insert("webmacdown", Some(false));
    let path = std::env::var_os("PCMANFM_FEATURES").map(std::path::PathBuf::from).unwrap_or_else(|| app.settings.frontend_dir.join("config/features.yml"));
    let Ok(text) = std::fs::read_to_string(path) else { return out };
    for line in text.lines() {
        let line = line.split(" #").next().unwrap_or("").trim_end();
        let Some((k, v)) = line.split_once(':') else { continue };
        let Some(name) = FEATURE_NAMES.iter().find(|n| **n == k.trim()) else { continue };
        let b = match v.trim().trim_matches(|c| c == '"' || c == '\'').to_lowercase().as_str() {
            "true" | "yes" | "on" | "y" => Some(true),
            "false" | "no" | "off" | "n" => Some(false),
            _ => None,
        };
        if b.is_some() || *name != "webmacdown" {
            out.insert(name, b);
        }
    }
    out
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
}

/// What this server can do: a feature whose outside tool is missing is reported off with the reason, so the page
/// hides it.
pub async fn version(State(app): State<Arc<App>>) -> Response {
    let health: Vec<(&str, bool, &str)> = vec![
        ("encrypt", true, ""), // built in: the .crypt.tar format, written here
        ("unar", on_path("unar") && on_path("lsar"), "unar/lsar not installed"),
        ("office", on_path("soffice"), "soffice not installed"),
        ("anydoc", true, ""), // built in
        ("video", on_path("ffmpeg") && on_path("ffprobe"), "ffmpeg/ffprobe not installed"),
        ("heic", on_path("heif-dec"), "heif-dec not installed"),
        ("exif", on_path("exiftool"), "exiftool not installed"),
        ("webmacdown", true, "probed by the browser"),
    ];
    let switches = feature_switches(&app);
    let mut features = serde_json::Map::new();
    let mut status = serde_json::Map::new();
    for (n, healthy, why) in health {
        let enabled = switches.get(n).copied().flatten() != Some(false);
        let active = enabled && healthy;
        let reason = if active { "" } else if !enabled { "switched off in features.yml" } else { why };
        features.insert(n.to_string(), json!(active));
        status.insert(n.to_string(), json!({"enabled": enabled, "healthy": healthy, "active": active, "reason": reason}));
    }
    // The page asks for the passphrase and names the format version it writes.
    let mode = json!("crypt");
    ok(json!({"version": VERSION, "compat": COMPAT_VERSION, "edition": "rust", "build": build_id(&app),
                "features": features, "feature_status": status, "encrypt_mode": mode, "encrypt_format": crate::api::cryptfmt::VERSION,
                "limits": {"walk_seconds": app.settings.max_walk_seconds, "find_seconds": app.settings.max_find_seconds}}))
}

pub async fn folders(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let app2 = app.clone();
    blocking(move || {
        let folders = app2.folders.get();
        let mut out = Vec::new();
        for e in folders.entries.iter().filter(|e| e.read) {
            let nested: Vec<Value> = folders
                .entries
                .iter()
                .filter(|o| o.path != e.path && o.path.starts_with(&e.path))
                .map(|o| o.to_json())
                .collect();
            let mut v = e.to_json();
            v["descendant_permissions"] = Value::Array(nested);
            v["exists"] = json!(e.path.is_dir());
            out.push(v);
        }
        Ok(ok(Value::Array(out)))
    })
    .await
}
