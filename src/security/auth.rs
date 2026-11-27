//! Optional built-in login, for a deployment without a reverse proxy that authenticates (M11).
//!
//! Off unless `PCMANFM_AUTH_FILE` names a file of `user:$argon2id$...` lines (make one with
//! `pcmanfm-web hash-password < password`). When on:
//! - every request but /login, /health, /manifest.json and /icons/ needs the session cookie: a page gets a redirect to
//!   /login, an API call 401;
//! - a `Remote-User` header from the client is dropped and replaced by the signed-in user, so code that trusts it (the
//!   WebMacDown token page, the refusal log) sees the real one;
//! - a failed login answers 403, so it lands in the refusal log fail2ban reads, and an address with
//!   `PCMANFM_AUTH_MAX_FAILURES` (5) failures in 15 minutes is refused for the rest of that window (429).
//! Sessions live in memory: a restart signs everyone out.

use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::app::App;
use crate::error::ApiError;

const COOKIE: &str = "pcmanfm_session";
const WINDOW: Duration = Duration::from_secs(15 * 60);
const OPEN_PATHS: &[&str] = &["/login", "/logout", "/health", "/manifest.json"];

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

static USERS: LazyLock<Option<HashMap<String, String>>> = LazyLock::new(|| {
    let file = env("PCMANFM_AUTH_FILE")?;
    // A configured but unreadable or empty file must not mean "no login": nobody gets in.
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| {
        eprintln!("PCMANFM_AUTH_FILE {file}: {e}; every login will fail");
        String::new()
    });
    Some(
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| l.split_once(':'))
            .map(|(u, h)| (u.to_string(), h.to_string()))
            .collect(),
    )
});
static SESSION_TTL: LazyLock<Duration> =
    LazyLock::new(|| Duration::from_secs_f64(env("PCMANFM_AUTH_SESSION_HOURS").and_then(|v| v.parse().ok()).unwrap_or(12.0f64) * 3600.0));
static MAX_FAILURES: LazyLock<usize> = LazyLock::new(|| env("PCMANFM_AUTH_MAX_FAILURES").and_then(|v| v.parse().ok()).unwrap_or(5));
static SECURE: LazyLock<bool> = LazyLock::new(|| env("PCMANFM_AUTH_SECURE_COOKIE").is_none_or(|v| v != "0"));
static SESSIONS: LazyLock<Mutex<HashMap<String, (String, Instant)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static FAILURES: LazyLock<Mutex<HashMap<IpAddr, Vec<Instant>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Checked against when the user is unknown, so a wrong name takes as long as a wrong password.
static DUMMY: LazyLock<String> = LazyLock::new(|| Argon2::default().hash_password(b"not a password").map(|h| h.to_string()).unwrap_or_default());

pub fn enabled() -> bool {
    USERS.is_some()
}

/// `pcmanfm-web hash-password`: the PHC line for a password read from stdin (first line).
pub fn hash_password_cli() -> i32 {
    let mut s = String::new();
    let _ = std::io::stdin().read_to_string(&mut s);
    let pw = s.lines().next().unwrap_or("");
    if pw.is_empty() {
        eprintln!("usage: echo -n 'password' | pcmanfm-web hash-password   (then write user:<hash> into PCMANFM_AUTH_FILE)");
        return 2;
    }
    match Argon2::default().hash_password(pw.as_bytes()) {
        Ok(h) => {
            println!("{h}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn token() -> String {
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).expect("random bytes");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn cookie_value(req: &Request) -> Option<String> {
    cookie_in(req.headers())
}

fn cookie_in(headers: &axum::http::HeaderMap) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|c| {
        let (k, v) = c.trim().split_once('=')?;
        (k == COOKIE).then(|| v.to_string())
    })
}

/// The user a request counts as, for the refusal log: the session's with the built-in login, else the login proxy's
/// Remote-User (dropped for a peer that bypasses the proxy).
pub fn verified_user(headers: &axum::http::HeaderMap, ext_only: bool) -> Option<String> {
    if enabled() {
        let t = cookie_in(headers)?;
        return SESSIONS.lock().unwrap().get(&t).filter(|(_, at)| at.elapsed() < *SESSION_TTL).map(|(u, _)| u.clone());
    }
    if ext_only {
        return None;
    }
    headers.get("remote-user").and_then(|v| v.to_str().ok()).map(str::to_string)
}

fn session_user(req: &Request) -> Option<String> {
    let t = cookie_value(req)?;
    let mut s = SESSIONS.lock().unwrap();
    // Expired sessions are swept at most once a minute: every request walked the whole table under the lock.
    static SWEPT: Mutex<Option<Instant>> = Mutex::new(None);
    let mut swept = SWEPT.lock().unwrap();
    if swept.is_none_or(|at| at.elapsed() > Duration::from_secs(60)) {
        s.retain(|_, (_, at)| at.elapsed() < *SESSION_TTL);
        *swept = Some(Instant::now());
    }
    s.get(&t).filter(|(_, at)| at.elapsed() < *SESSION_TTL).map(|(u, _)| u.clone())
}

fn set_cookie(value: &str, max_age: u64) -> HeaderValue {
    let secure = if *SECURE { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}")).unwrap()
}

fn login_page(message: &str, status: StatusCode) -> Response {
    let msg = if message.is_empty() { String::new() } else { format!("<p class=e>{message}</p>") };
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width'><title>PCManFM-Web: sign in</title>\
<style>body{{font:16px system-ui;background:#2b2d31;color:#ddd;display:grid;place-items:center;height:100vh;margin:0}}\
form{{display:grid;gap:.6em;width:16em}}input,button{{font:inherit;padding:.4em}}.e{{color:#f88}}</style></head>\
<body><form method=post action=/login><h2>PCManFM-Web</h2>{msg}<input name=user autocomplete=username placeholder=User autofocus>\
<input name=password type=password autocomplete=current-password placeholder=Password><button>Sign in</button></form></body></html>"
    );
    let mut r = (status, html).into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("content-security-policy", HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'"));
    r
}


async fn login(peer: IpAddr, req: Request) -> Response {
    if req.method() != Method::POST {
        return login_page("", StatusCode::OK);
    }
    // The attempt counts as a failure from the start and is taken back only when it succeeds: checked first and
    // counted after the (slow, memory-hungry) Argon2 check, any number of attempts sent at once all passed the limit.
    let attempt = Instant::now();
    {
        let mut f = FAILURES.lock().unwrap();
        f.retain(|_, v| {
            v.retain(|t| t.elapsed() < WINDOW);
            !v.is_empty()
        });
        let mine = f.entry(peer).or_default();
        if mine.len() >= *MAX_FAILURES {
            return login_page("Too many failed attempts; try again later.", StatusCode::TOO_MANY_REQUESTS);
        }
        mine.push(attempt);
    }
    let bytes = axum::body::to_bytes(req.into_body(), 16 * 1024).await.unwrap_or_default();
    let form: HashMap<String, String> = serde_urlencoded::from_bytes(&bytes).unwrap_or_default();
    let user = form.get("user").cloned().unwrap_or_default();
    let pw = form.get("password").cloned().unwrap_or_default();
    let users = USERS.as_ref().cloned().unwrap_or_default();
    let good = tokio::task::spawn_blocking(move || {
        let hash = users.get(&user).cloned();
        let ok = Argon2::default().verify_password(pw.as_bytes(), hash.as_deref().unwrap_or(&DUMMY)).is_ok();
        (ok && hash.is_some()).then_some(user)
    })
    .await
    .ok()
    .flatten();
    let Some(user) = good else {
        // 403: the guard writes it to the refusal log, where fail2ban sees it.
        return login_page("Wrong user or password.", StatusCode::FORBIDDEN);
    };
    if let Some(v) = FAILURES.lock().unwrap().get_mut(&peer) {
        v.retain(|t| *t != attempt);
    }
    let t = token();
    SESSIONS.lock().unwrap().insert(t.clone(), (user, Instant::now()));
    let mut r = (StatusCode::SEE_OTHER, [(header::LOCATION, "/")]).into_response();
    r.headers_mut().insert(header::SET_COOKIE, set_cookie(&t, SESSION_TTL.as_secs()));
    r
}

pub async fn auth(State(_app): State<Arc<App>>, mut req: Request, next: Next) -> Response {
    if !enabled() {
        return next.run(req).await;
    }
    // R495: failures count per client, not per connection: behind a reverse proxy every connection comes from the
    // proxy, and five wrong passwords from anyone locked everyone out.
    let sock = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let peer = crate::security::guards::client_ip(sock, req.headers()).parse::<IpAddr>().unwrap_or(IpAddr::from([0, 0, 0, 0]));
    req.headers_mut().remove("remote-user");
    let path = req.uri().path().to_string();
    if path == "/login" {
        return login(peer, req).await;
    }
    if path == "/logout" {
        if req.method() != Method::POST {
            return ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response();
        }
        if let Some(t) = cookie_value(&req) {
            SESSIONS.lock().unwrap().remove(&t);
        }
        let mut r = (StatusCode::SEE_OTHER, [(header::LOCATION, "/login")]).into_response();
        r.headers_mut().insert(header::SET_COOKIE, set_cookie("", 0));
        return r;
    }
    if OPEN_PATHS.contains(&path.as_str()) || path.starts_with("/icons/") {
        return next.run(req).await;
    }
    match session_user(&req) {
        Some(user) => {
            if let Ok(v) = HeaderValue::from_str(&user) {
                req.headers_mut().insert("remote-user", v);
            }
            next.run(req).await
        }
        None if path.starts_with("/api/") => ApiError::new(StatusCode::UNAUTHORIZED, "sign in first").into_response(),
        None => (StatusCode::SEE_OTHER, [(header::LOCATION, "/login")], Body::empty()).into_response(),
    }
}
