pub mod isolate;
pub mod archive;
pub mod crypt;
pub mod cryptfmt;
pub mod docs;
pub mod exif_names;
pub mod ext;
pub mod extract;
pub mod fileview;
pub mod files;
pub mod nav;
pub mod find;
pub mod imgmeta;
pub mod junk;
pub mod ops;
pub mod media;
pub mod pages;
pub mod photos;
pub mod styles;
pub mod text;
pub mod thumb;
pub mod previews;
pub mod reads;
pub mod rotate_px;
pub mod search;
pub mod state;
pub mod trash;
pub mod viewing;
pub mod zipping;

use std::fmt::Write;

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

/// Flask's jsonify(): keys sorted, no spaces, everything past ASCII escaped, a newline at the end. The page does not
/// care, but byte-identical answers let the compatibility tests compare the two editions directly.
pub fn py_json_bytes(v: &Value) -> String {
    let compact = serde_json::to_string(v).expect("json");
    let mut out = String::with_capacity(compact.len() + 1);
    for c in compact.chars() {
        // Outside strings JSON is plain ASCII, so every such character is inside one.
        if (c as u32) >= 0x7f {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                let _ = write!(out, "\\u{unit:04x}");
            }
        } else {
            out.push(c);
        }
    }
    out.push('\n');
    out
}

pub fn py_json(status: StatusCode, v: &Value) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], py_json_bytes(v)).into_response()
}

pub fn ok(v: Value) -> Response {
    py_json(StatusCode::OK, &v)
}

/// json.dumps() with its defaults: ", " and ": " between items, everything past ASCII escaped. For the state files the
/// Python edition also reads and writes.
pub fn py_dumps(v: &Value) -> String {
    match v {
        Value::String(s) => crate::security::guards::py_json_str(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_dumps).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter().map(|(k, v)| format!("{}: {}", crate::security::guards::py_json_str(k), py_dumps(v))).collect::<Vec<_>>().join(", ")
        ),
        other => other.to_string(),
    }
}

/// Python truthiness of a JSON value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// The body as Flask's `request.get_json(silent=True)` reads it: JSON only when the request says it is JSON, and
/// nothing (rather than an error) when it is not or does not parse.
pub struct JsonBody(pub Option<Value>);

/// The largest JSON body (R485): room for the biggest save (`PCMANFM_MAX_WRITE_BYTES`, JSON-escaped) and nothing more.
/// Parsed JSON takes up to ~18 times its text in memory (an array of small numbers), so the cap was what let one
/// 64 MB request reach 1.2 GB.
pub static MAX_JSON_BODY: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
    let write = std::env::var("PCMANFM_MAX_WRITE_BYTES").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(8 * 1024 * 1024);
    write * 2 + 1024 * 1024
});
/// A body above this is parsed one at a time: the next waits for it (or 503 after a while).
const BIG_JSON_BODY: usize = 1024 * 1024;
static BIG_JSON: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

impl<S: Send + Sync> axum::extract::FromRequest<S> for JsonBody {
    type Rejection = crate::error::ApiError;

    async fn from_request(req: axum::extract::Request, _: &S) -> Result<Self, Self::Rejection> {
        let ct = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
        let mime = ct.split(';').next().unwrap_or("").trim().to_string();
        let is_json = mime == "application/json" || (mime.starts_with("application/") && mime.ends_with("+json"));
        let too_large = || crate::error::ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "The data value transmitted exceeds the capacity limit.");
        let declared = req.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
        if declared.is_some_and(|n| n > *MAX_JSON_BODY) {
            return Err(too_large());
        }
        // Without a length but chunked, a body is assumed big until it is read; with neither there is no body.
        let chunked = req.headers().contains_key(header::TRANSFER_ENCODING);
        let _big = if declared.map_or(chunked, |n| n > BIG_JSON_BODY) {
            match tokio::time::timeout(std::time::Duration::from_secs(30), BIG_JSON.acquire()).await {
                Ok(Ok(p)) => Some(p),
                _ => {
                    let mut e = crate::error::ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "busy with another large request, try again in a moment");
                    e.headers.push((header::RETRY_AFTER, "5".into()));
                    return Err(e);
                }
            }
        } else {
            None
        };
        let bytes = axum::body::to_bytes(req.into_body(), *MAX_JSON_BODY).await.map_err(|_| too_large())?;
        if !is_json {
            return Ok(JsonBody(None));
        }
        let v = serde_json::from_slice(&bytes).ok();
        drop(bytes);
        Ok(JsonBody(v))
    }
}

impl JsonBody {
    /// body_json(): a JSON object, or 400.
    pub fn object(self) -> Result<serde_json::Map<String, Value>, crate::error::ApiError> {
        match self.0 {
            Some(Value::Object(o)) => Ok(o),
            _ => Err(crate::error::ApiError::bad("expected a JSON object body")),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dumps_like_python() {
        let v = serde_json::json!({"a": ["x", "é"], "b": 1.5, "c": null});
        assert_eq!(super::py_dumps(&v), "{\"a\": [\"x\", \"\\u00e9\"], \"b\": 1.5, \"c\": null}");
    }

    use super::*;

    #[test]
    fn like_flask() {
        let v = serde_json::json!({"b": 1.5, "a": "é\u{7f}😀", "c": 1795564847.4096694_f64, "d": 30.0});
        assert_eq!(py_json_bytes(&v), "{\"a\":\"\\u00e9\\u007f\\ud83d\\ude00\",\"b\":1.5,\"c\":1795564847.4096694,\"d\":30.0}\n");
    }
}
