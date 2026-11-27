//! Errors answer `{"error": "..."}` with the status code, as the Python server's handlers do. A 403 also says what kind
//! of refusal it was, so the refusal log can leave out the machine's own permission errors (not somebody probing) and
//! tag the cross-site and unknown-host refusals the fail2ban jail ignores.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A refusal by the app's own rules: logged, and counted by fail2ban.
    Rule,
    /// The operating system said no (a folder the app's user cannot read): not logged.
    OsError,
    Csrf,
    Host,
}

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    pub refusal: Refusal,
    pub headers: Vec<(axum::http::HeaderName, String)>,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> ApiError {
        ApiError { status, message: message.into(), refusal: Refusal::Rule, headers: Vec::new() }
    }

    pub fn bad(message: impl Into<String>) -> ApiError {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn refused(message: impl Into<String>) -> ApiError {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    pub fn with_refusal(mut self, kind: Refusal) -> ApiError {
        self.refusal = kind;
        self
    }

    /// Flask's own text for a route that does not exist.
    pub fn not_found() -> ApiError {
        Self::new(
            StatusCode::NOT_FOUND,
            "The requested URL was not found on the server. If you entered the URL manually please check your spelling and try again.",
        )
    }
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> ApiError {
        use std::io::ErrorKind::*;
        let status = match e.kind() {
            NotFound => StatusCode::NOT_FOUND,
            PermissionDenied => StatusCode::FORBIDDEN,
            // A name taken meanwhile is a conflict and a full disk is the disk's: neither is the server failing.
            AlreadyExists => StatusCode::CONFLICT,
            StorageFull | QuotaExceeded => StatusCode::INSUFFICIENT_STORAGE,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        // Python answers e.strerror ("No such file or directory"), without Rust's " (os error 2)".
        let text = e.to_string();
        let text = text.split(" (os error").next().unwrap_or(&text).to_string();
        ApiError { status, message: text, refusal: Refusal::OsError, headers: Vec::new() }
    }
}

impl From<rustix::io::Errno> for ApiError {
    fn from(e: rustix::io::Errno) -> ApiError {
        std::io::Error::from(e).into()
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut resp = crate::api::py_json(self.status, &serde_json::json!({"error": self.message}));
        for (k, v) in self.headers {
            if let Ok(v) = v.parse() {
                resp.headers_mut().insert(k, v);
            }
        }
        resp.extensions_mut().insert(self.refusal);
        resp
    }
}

pub type ApiResult<T> = Result<T, ApiError>;
