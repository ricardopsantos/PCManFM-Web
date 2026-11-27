//! The guards that run around every request, because the app has no login of its own:
//! - Host guard: an unknown `Host` name is refused (a DNS-rebinding page reading files through a visitor's browser).
//! - CSRF guard: a change requested by another site (with the proxy's session cookie) is refused.
//! - Security headers on every answer.
//! - Every 403 the app decides is written as one JSON line for fail2ban, byte for byte the Python server's format.

use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::app::App;
use crate::error::{ApiError, Refusal};

/// werkzeug's request.host: the Host header (HTTP/2: the authority), less a default ":80".
pub fn request_host(req: &Request, fallback: &str) -> String {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .or_else(|| req.uri().authority().map(|a| a.to_string()))
        .unwrap_or_else(|| fallback.to_string());
    host.strip_suffix(":80").map(str::to_string).unwrap_or(host)
}

fn host_name(host: &str) -> String {
    let name = if host.ends_with(']') { host } else { host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host) };
    name.trim_matches(|c| c == '[' || c == ']').to_lowercase()
}

/// urlsplit(origin).netloc
fn netloc(url: &str) -> &str {
    match url.find("//") {
        Some(i) if url[..i].chars().all(|c| c.is_ascii_alphanumeric() || "+-.:".contains(c)) => {
            let rest = &url[i + 2..];
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            &rest[..end]
        }
        _ => "",
    }
}

/// Python's ipaddress `is_private or is_loopback` (3.13 tables): only a peer like that is trusted as our own proxy.
pub fn is_private(addr: &str) -> bool {
    let Ok(ip) = addr.parse::<IpAddr>() else { return false };
    match ip {
        IpAddr::V4(v4) => v4_private(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4_private(v4);
            }
            let s = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || (s[0] & 0xfe00) == 0xfc00                                // fc00::/7
                || (s[0] & 0xffc0) == 0xfe80                                // fe80::/10
                || (s[0] == 0x2001 && s[1] == 0x0db8)                        // 2001:db8::/32
                || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0)  // 100::/64
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 1)          // 64:ff9b:1::/48
                || s[0] == 0x2002                                           // 2002::/16
                || (s[0] == 0x2001 && s[1] < 0x0200)                         // 2001::/23
        }
    }
}

fn v4_private(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    let n = u32::from(ip);
    let within = |net: u32, bits: u32| n >> (32 - bits) == net >> (32 - bits);
    o[0] == 0
        || o[0] == 10
        || o[0] == 127
        || (o[0] == 169 && o[1] == 254)
        || within(0xac10_0000, 12)          // 172.16.0.0/12
        || within(0xc000_0000, 29)          // 192.0.0.0/29
        || within(0xc000_00aa, 31)          // 192.0.0.170/31
        || within(0xc000_0200, 24)          // 192.0.2.0/24
        || (o[0] == 192 && o[1] == 168)
        || within(0xc612_0000, 15)          // 198.18.0.0/15
        || within(0xc633_6400, 24)          // 198.51.100.0/24
        || within(0xcb00_7100, 24)          // 203.0.113.0/24
        || o[0] >= 240                      // 240.0.0.0/4 and 255.255.255.255
}

/// The address to log and ban. A forwarding header is believed only from our own proxy, and only its last hop.
pub fn client_ip(peer: Option<SocketAddr>, headers: &HeaderMap) -> String {
    let remote = peer.map(|p| p.ip().to_canonical().to_string()).unwrap_or_else(|| "unknown".into());
    if is_private(&remote) {
        let xff = headers.get("x-forwarded-for").and_then(|h| h.to_str().ok()).unwrap_or("");
        if let Some(last) = xff.split(',').map(str::trim).filter(|h| !h.is_empty()).last() {
            return last.to_string();
        }
    }
    remote
}

/// json.dumps() of a string with ensure_ascii: what the Python server writes, and what the jail's regex expects.
pub fn py_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn query_value(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let decode = |s: &str| percent_encoding::percent_decode_str(&s.replace('+', " ")).decode_utf8_lossy().into_owned();
        if decode(k) == key {
            let v = decode(v);
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// The path a refused request was after: query, then form, then JSON body (Python's `_refused_path`).
fn refused_path(query: &str, content_type: &str, body: &[u8]) -> String {
    let keys = ["path", "src", "dest_dir"];
    let form = if content_type.starts_with("application/x-www-form-urlencoded") {
        String::from_utf8_lossy(body).into_owned()
    } else {
        String::new()
    };
    for source in [query, form.as_str()] {
        for k in keys {
            if let Some(v) = query_value(source, k) {
                return v;
            }
        }
    }
    if content_type.starts_with("application/json") {
        if let Ok(serde_json::Value::Object(o)) = serde_json::from_slice::<serde_json::Value>(body) {
            for k in ["path", "src", "dest_dir", "dest"] {
                if let Some(serde_json::Value::String(s)) = o.get(k) {
                    if !s.is_empty() {
                        return s.clone();
                    }
                }
            }
        }
    }
    String::new()
}

struct Seen {
    ip: String,
    user: String,
    method: String,
    path: String,
    uri_path: String,
}

fn log_refusal(app: &App, seen: &Seen, kind: Refusal) {
    let action = match kind {
        Refusal::Csrf => "csrf".to_string(),
        Refusal::Host => "host".to_string(),
        _ => match seen.uri_path.rsplit('/').next() {
            Some(a) if !a.is_empty() => a.to_string(),
            _ => "page".to_string(),
        },
    };
    let path: String = seen.path.chars().take(500).collect();
    let line = format!(
        "{{\"ts\": {}, \"ip\": {}, \"user\": {}, \"action\": {}, \"method\": {}, \"path\": {}, \"status\": 403}}\n",
        py_json_str(&chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%z").to_string()),
        py_json_str(&seen.ip),
        py_json_str(&seen.user),
        py_json_str(&action),
        py_json_str(&seen.method),
        py_json_str(&path),
    );
    let file = &app.settings.deny_log;
    let _lock = app.log_lock.lock().unwrap();
    // A log that cannot be written must not turn a refusal into an error.
    let _ = (|| -> std::io::Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if std::fs::metadata(file).map(|m| m.len() > app.settings.max_log_bytes).unwrap_or(false) {
            let mut old = file.as_os_str().to_os_string();
            old.push(".1");
            std::fs::rename(file, old)?; // one older generation is kept
        }
        std::fs::OpenOptions::new().create(true).append(true).open(file)?.write_all(line.as_bytes())
    })();
}

const BODY_KEEP: usize = 1024 * 1024;

/// What a peer in `PCMANFM_EXT_ONLY_NETS` may reach (R486): the editor grant, whose bearer token is its own check.
const EXT_ONLY_PATHS: &[&str] = &["/health", "/api/ext/ping", "/api/ext/read", "/api/ext/write"];

/// One `a.b.c.d/n` or `v6/n` network.
#[derive(Debug, Clone)]
pub struct Net(IpAddr, u8);

impl Net {
    pub fn parse(s: &str) -> Option<Net> {
        let s = s.trim();
        // A prefix that is not a number ("10.0.0.0/abc", "10.0.0.0/") is a bad entry, not a single address: it was
        // read as /32, so the server started with a network list other than the one written.
        let (ip, bits): (&str, Option<u8>) = match s.split_once('/') {
            Some((a, b)) => (a, Some(b.trim().parse().ok()?)),
            None => (s, None),
        };
        let ip: IpAddr = ip.trim().parse().ok()?;
        let max = if ip.is_ipv4() { 32 } else { 128 };
        let bits = bits.unwrap_or(max);
        if bits > max {
            return None;
        }
        // An IPv4-mapped network (::ffff:10.0.0.0/104) is the IPv4 one: the addresses it is matched with are
        // canonical, so as written it matched nothing.
        match ip {
            IpAddr::V6(v6) if bits >= 96 && v6.to_ipv4_mapped().is_some() => Some(Net(IpAddr::V4(v6.to_ipv4_mapped()?), bits - 96)),
            _ => Some(Net(ip, bits)),
        }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        match (self.0, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => self.1 == 0 || (u32::from(n) ^ u32::from(a)) >> (32 - self.1 as u32) == 0,
            (IpAddr::V6(n), IpAddr::V6(a)) => self.1 == 0 || (u128::from(n) ^ u128::from(a)) >> (128 - self.1 as u32) == 0,
            _ => false,
        }
    }
}

/// `PCMANFM_EXT_ONLY_NETS`: a comma-separated list; `!addr` excludes an address or network (the network's gateway,
/// through which the host's published port reaches the container). A bad entry stops the server at start-up.
pub fn ext_only_nets_from_env() -> ExtOnly {
    parse_ext_only(&std::env::var("PCMANFM_EXT_ONLY_NETS").unwrap_or_default())
}

#[derive(Debug, Clone, Default)]
pub struct ExtOnly {
    pub nets: Vec<Net>,
    pub except: Vec<Net>,
}

impl ExtOnly {
    pub fn contains(&self, ip: IpAddr) -> bool {
        self.nets.iter().any(|n| n.contains(ip)) && !self.except.iter().any(|n| n.contains(ip))
    }
}

pub fn parse_ext_only(v: &str) -> ExtOnly {
    let mut out = ExtOnly::default();
    for s in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (list, s) = match s.strip_prefix('!') { Some(r) => (&mut out.except, r), None => (&mut out.nets, s) };
        list.push(Net::parse(s).unwrap_or_else(|| panic!("PCMANFM_EXT_ONLY_NETS: {s:?} is not an address or network")));
    }
    out
}

pub async fn guard(State(app): State<Arc<App>>, mut req: Request, next: Next) -> Response {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    // R486: a peer that reaches the container directly (another app on a shared network), not through the login
    // proxy, gets the editor grant and nothing else, and can never claim a signed-in user.
    let ext_only = peer.is_some_and(|p| app.settings.ext_only_nets.contains(p.ip()));
    if ext_only {
        req.headers_mut().remove("remote-user");
    }
    let fallback = format!("{}:{}", app.settings.host, app.settings.port);
    let host = request_host(&req, &fallback);
    let is_api = req.uri().path().starts_with("/api/");
    let headers = req.headers().clone();
    let method = req.method().clone();
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let uri_path = req.uri().path().to_string();

    // A small form or JSON body is kept, so that a refusal can say which path it was for; the handler still gets it.
    let small = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok())
        .is_some_and(|n| n <= BODY_KEEP);
    let (req, body) = if small && (content_type.starts_with("application/json") || content_type.starts_with("application/x-www-form-urlencoded")) {
        let (parts, b) = req.into_parts();
        let bytes = axum::body::to_bytes(b, BODY_KEEP).await.unwrap_or_default();
        (Request::from_parts(parts, Body::from(bytes.clone())), bytes)
    } else {
        (req, bytes::Bytes::new())
    };

    let refusal = if ext_only && !EXT_ONLY_PATHS.contains(&uri_path.as_str()) {
        Some(ApiError::refused("this address may only use the editor grant"))
    } else if !app.settings.allowed_hosts.contains(&host_name(&host)) {
        Some(ApiError::refused("unknown host: add it to PCMANFM_ALLOWED_HOSTS").with_refusal(Refusal::Host))
    } else if ![Method::GET, Method::HEAD, Method::OPTIONS].contains(&method) {
        let site = headers.get("sec-fetch-site").map(|v| v.to_str().unwrap_or("?"));
        let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()).filter(|o| !o.is_empty());
        if site.is_some_and(|s| s != "same-origin" && s != "none") {
            Some(ApiError::refused("cross-site request refused").with_refusal(Refusal::Csrf))
        } else if origin.is_some_and(|o| netloc(o) != host) {
            Some(ApiError::refused("cross-origin request refused").with_refusal(Refusal::Csrf))
        } else {
            None
        }
    } else {
        None
    };
    let mut resp = match refusal {
        Some(e) => e.into_response(),
        None => next.run(req).await,
    };

    if resp.status() == StatusCode::FORBIDDEN {
        let kind = resp.extensions().get::<Refusal>().copied().unwrap_or(Refusal::Rule);
        if kind != Refusal::OsError {
            let seen = Seen {
                ip: client_ip(peer, &headers),
                // R488: the user the request was checked as, never a header the client chose.
                user: crate::security::auth::verified_user(&headers, ext_only).unwrap_or_else(|| "-".into()),
                method: method.to_string(),
                path: refused_path(&query, &content_type, &body),
                uri_path,
            };
            let app2 = app.clone();
            let _ = tokio::task::spawn_blocking(move || log_refusal(&app2, &seen, kind)).await;
        }
    }
    let h = resp.headers_mut();
    h.entry("x-content-type-options").or_insert(HeaderValue::from_static("nosniff"));
    h.entry("referrer-policy").or_insert(HeaderValue::from_static("same-origin"));
    if is_api {
        h.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_matches_python() {
        for a in ["127.0.0.1", "10.1.2.3", "192.168.0.10", "172.20.0.1", "::1", "fd7a:115c:a1e0::1", "::ffff:10.0.0.1"] {
            assert!(is_private(a), "{a}");
        }
        // CGNAT (Tailscale's 100.x addresses) is not private to Python 3.13 either.
        for a in ["100.101.102.103", "8.8.8.8", "2606:4700::1111", "nonsense"] {
            assert!(!is_private(a), "{a}");
        }
    }

    #[test]
    fn json_like_python() {
        assert_eq!(py_json_str("a\"b\\c\né"), "\"a\\\"b\\\\c\\n\\u00e9\"");
        assert_eq!(py_json_str("😀"), "\"\\ud83d\\ude00\"");
    }

    #[test]
    fn hosts_and_origins() {
        assert_eq!(host_name("Example.COM:9530"), "example.com");
        assert_eq!(host_name("[::1]:9530"), "::1");
        assert_eq!(host_name("[::1]"), "::1");
        assert_eq!(netloc("https://a.b:9533"), "a.b:9533");
        assert_eq!(netloc("null"), "");
    }

    #[test]
    fn refused_path_sources() {
        assert_eq!(refused_path("x=1&path=%2Fetc%2Fshadow", "", b""), "/etc/shadow");
        assert_eq!(refused_path("", "application/json", br#"{"dest":"/d","other":1}"#), "/d");
        assert_eq!(refused_path("", "application/x-www-form-urlencoded", b"src=%2Fa"), "/a");
    }
}
