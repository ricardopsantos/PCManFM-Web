//! Office documents: `/api/odf-preview` (the document as a PDF, by headless LibreOffice) and `/api/anydoc-preview`
//! (its text as HTML, by the anydoc library: lighter than the PDF, and readable on phones that cannot show a PDF
//! inside a page). Both are cached as derived copies.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Seek};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;

use crate::api::files::{send_file, Opened};
use crate::api::media::{derived, hex, run_tool, Version};
use crate::api::styles::{PREVIEW_CSP, PREVIEW_STYLE};
use crate::api::text::{escape, file_view_kind, render_markdown};
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::security::paths::{open_checked, Guard, Want};

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

static MAX_ODF_BYTES: LazyLock<u64> = LazyLock::new(|| env_u64("PCMANFM_MAX_ODF_MB", 200) * 1024 * 1024);
static ODF_TIMEOUT: LazyLock<u64> = LazyLock::new(|| env_u64("PCMANFM_ODF_TIMEOUT", 90));

fn unsupported(m: &str) -> ApiError {
    ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, m)
}

/// Where converters work: beside the state, not in a small /tmp.
pub(crate) fn spool_dir(app: &App) -> ApiResult<PathBuf> {
    let d = app.settings.state_dir.join("upload-tmp");
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// _document(): a readable, previewable, not secret, not too large document; its checked descriptor.
fn document(g: &Guard, raw: Option<&str>) -> ApiResult<(PathBuf, std::os::fd::OwnedFd)> {
    let resolved = g.resolve(Some(raw.unwrap_or("")), Perm::Read, false)?.path;
    if !resolved.is_file() {
        return Err(ApiError::bad("not a file"));
    }
    if file_view_kind(&resolved) != Some("document") {
        return Err(ApiError::bad("not a previewable document format"));
    }
    // A converted document cannot be masked line by line, so a secret one (passwords.xlsx) is not shown at all.
    g.block_if_secret(&resolved, "document preview")?;
    let fd = open_checked(g.folders, &resolved, Want::File)?;
    if rustix::fs::fstat(&fd)?.st_size as u64 > *MAX_ODF_BYTES {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "this document is too large to preview; use Download"));
    }
    Ok((resolved, fd))
}

fn read_all(fd: &std::os::fd::OwnedFd) -> ApiResult<Vec<u8>> {
    let mut f = std::fs::File::from(fd.try_clone()?);
    f.rewind()?;
    let mut b = Vec::new();
    f.read_to_end(&mut b)?;
    Ok(b)
}

/// A private work folder, removed with everything in it when dropped.
struct WorkDir(PathBuf);

impl WorkDir {
    fn new(app: &App, prefix: &str) -> ApiResult<WorkDir> {
        let p = spool_dir(app)?.join(format!("{prefix}{}", hex(16)));
        std::fs::DirBuilder::new().mode(0o700).create(&p)?;
        Ok(WorkDir(p))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

use std::os::unix::fs::DirBuilderExt;

pub async fn odf_preview(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    let opened = blocking(move || {
        app.with_guard(|g| {
            let (resolved, fd) = document(g, q.get("path").map(String::as_str))?;
            let v = Version::of(&resolved, &fd)?;
            let out = derived(&app, &v, "odf-preview", "pdf", |tmp| {
                // soffice gets a copy of the checked file, never the path: it names its output after the input and
                // would follow whatever the path points at by then. Its own throwaway profile: it refuses to start a
                // second instance on a shared one, and nothing should persist between runs.
                let work = WorkDir::new(&app, "lo-")?;
                let (profile, outdir) = (work.0.join("profile"), work.0.join("out"));
                std::fs::create_dir(&outdir)?;
                let ext = resolved.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                let input = work.0.join(format!("document.{ext}"));
                // Streamed: read whole first, a 200 MB document sat in memory only to be written out again.
                let mut src = std::fs::File::from(fd.try_clone()?);
                src.rewind()?;
                std::io::copy(&mut src, &mut std::fs::File::create(&input)?)?;
                let args: Vec<OsString> = vec![
                    "--headless".into(),
                    "--norestore".into(),
                    format!("-env:UserInstallation=file://{}", profile.display()).into(),
                    "--convert-to".into(),
                    "pdf".into(),
                    "--outdir".into(),
                    outdir.clone().into(),
                    input.into(),
                ];
                let ok = run_tool("soffice", &args, &[], *ODF_TIMEOUT as f64, "document preview", true, 5.0)?;
                let produced = outdir.join("document.pdf");
                if !ok || !produced.is_file() {
                    return Err(unsupported("could not convert this document to a preview"));
                }
                std::fs::rename(&produced, tmp).or_else(|_| std::fs::copy(&produced, tmp).map(|_| ()))?;
                Ok(())
            })?;
            Opened::new(std::fs::File::open(&out)?.into(), out, "application/pdf".into())
        })
    })
    .await?;
    send_file(opened, &headers, false, 0, false).await
}

pub async fn anydoc_preview(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    let opened = blocking(move || {
        app.with_guard(|g| {
            let (resolved, fd) = document(g, q.get("path").map(String::as_str))?;
            let v = Version::of(&resolved, &fd)?;
            let out = derived(&app, &v, "anydoc-preview", "html", |tmp| {
                let bytes = read_all(&fd)?;
                // The content names the format; the extension only when the content does not.
                let format = anydoc::Format::from_bytes(&bytes).or_else(|| anydoc::Format::from_path(&resolved));
                let text = format
                    .and_then(|f| std::panic::catch_unwind(|| anydoc::to_markdown_bytes(&bytes, f)).ok())
                    .and_then(Result::ok)
                    .ok_or_else(|| unsupported("could not convert this document to a text preview"))?;
                // Python-Markdown's output never ends in a newline.
                let body = render_markdown(g, &text, &resolved).trim_end().to_string();
                let name = escape(&resolved.file_name().unwrap_or_default().to_string_lossy());
                std::fs::write(
                    tmp,
                    format!("<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{name}</title><style>{PREVIEW_STYLE}</style></head><body>{body}</body></html>"),
                )?;
                Ok(())
            })?;
            Opened::new(std::fs::File::open(&out)?.into(), out, "text/html".into())
        })
    })
    .await?;
    let mut r = send_file(opened, &headers, false, 0, false).await?;
    r.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(PREVIEW_CSP));
    Ok(r)
}
