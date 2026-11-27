//! `/api/file-view`: a standalone page for one file (name, size, Download, Show in folder, Previous / Next, Rotate,
//! Delete) with the content below; and its two form posts, `/api/file-view/delete` and `/api/file-view/rotate`. The
//! page runs no script but the one-line photo fallback, allowed by a per-response nonce.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::api::media::on_path;
use crate::api::ops::{open_parent, real_dir, source};
use crate::api::photos::{rotate_core, PIXEL_ROTATE_EXT, TAG_ROTATE_EXT};
use crate::api::state::state_paths_changed;
use crate::api::styles::{CODE_CSS, FILE_VIEW_CSP, FILE_VIEW_STYLE_TAIL, HOUSE_TOKENS, IMG_FALLBACK_JS};
use crate::api::text::{escape, file_view_kind, quote, read_text_file, suffix, syntax_for, tokenize, HIGHLIGHT_MAX_BYTES};
use crate::api::trash::move_to_trash;
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::fsops;
use crate::security::paths::{open_checked, Guard, Want};

fn size_label(n: u64) -> String {
    let mut v = n as f64;
    for unit in ["bytes", "KiB", "MiB", "GiB"] {
        if v < 1024.0 || unit == "GiB" {
            return if unit == "bytes" { format!("{n} bytes") } else { format!("{v:.1} {unit}") };
        }
        v /= 1024.0;
    }
    unreachable!()
}

/// Pygments' HtmlFormatter escaping.
fn pyg_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// The highlighted source, one table row per line, styled like Pygments' HtmlFormatter output.
fn code_table(name: &str, text: &str) -> String {
    let coloured = if within_highlight_limit(text) { syntax_for(name).and_then(|s| tokenize(s, text)) } else { None };
    let (mut lines, css): (Vec<String>, &str) = match coloured {
        Some(ls) => (
            ls.iter()
                .map(|l| l.iter().map(|(c, t)| if c.is_empty() { pyg_escape(t) } else { format!("<span class=\"{c}\">{}</span>", pyg_escape(t)) }).collect())
                .collect(),
            CODE_CSS,
        ),
        None => (text.split('\n').map(escape).collect(), ""),
    };
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let rows: String = lines.iter().enumerate().map(|(i, l)| format!("<tr><td class=\"ln\">{}</td><td>{}</td></tr>", i + 1, if l.is_empty() { " " } else { l })).collect();
    format!("<style>{css}</style><table class=\"code\">{rows}</table>")
}

/// Counting characters walks the whole text; a text no longer in bytes than the limit is within it in characters.
fn within_highlight_limit(text: &str) -> bool {
    text.len() <= *HIGHLIGHT_MAX_BYTES || text.chars().count() <= *HIGHLIGHT_MAX_BYTES
}

/// re.split(r"(\d+)", s.casefold()): text, number, text, ... (always starting with text, maybe empty).
fn natural_parts(s: &str) -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = vec![(false, String::new())];
        for c in s.to_lowercase().chars() {
            let d = c.is_ascii_digit();
            if out.last().unwrap().0 != d {
                out.push((d, String::new()));
            }
            out.last_mut().unwrap().1.push(c);
        }
        out
}

/// _natural_key(): digits compare as numbers, the rest case-folded.
fn natural_parts_cmp(pa: &[(bool, String)], pb: &[(bool, String)]) -> Ordering {
    for (x, y) in pa.iter().zip(pb) {
        let o = if x.0 && y.0 {
            let (tx, ty) = (x.1.trim_start_matches('0'), y.1.trim_start_matches('0'));
            tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty))
        } else {
            x.1.cmp(&y.1)
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    pa.len().cmp(&pb.len())
}

/// (previous, next) among the files of the folder that have a viewer page, in natural name order, dot files left
/// out. Links are not followed.
fn neighbours(g: &Guard, resolved: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let parent = resolved.parent().unwrap_or(Path::new("/"));
    let Ok(dir) = open_checked(g.folders, parent, Want::Dir) else { return (None, None) };
    let mut names: Vec<String> = fsops::names(&dir)
        .unwrap_or_default()
        .into_iter()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.') && !g.hidden_from_walk(n) && file_view_kind(Path::new(n)).is_some())
        .filter(|n| fsops::lstat(&dir, std::ffi::OsStr::new(n)).is_ok_and(|st| fsops::file_type(&st) == rustix::fs::FileType::RegularFile))
        .collect();
    // Each name split once: split inside the comparison, a folder of 5,000 names allocated ~120,000 times.
    let mut keyed: Vec<(Vec<(bool, String)>, String)> = names.drain(..).map(|n| (natural_parts(&n), n)).collect();
    keyed.sort_by(|a, b| natural_parts_cmp(&a.0, &b.0));
    names = keyed.into_iter().map(|k| k.1).collect();
    let me = resolved.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(i) = names.iter().position(|n| *n == me) else { return (None, None) };
    (i.checked_sub(1).map(|j| parent.join(&names[j])), names.get(i + 1).map(|n| parent.join(n)))
}

fn view_url(p: &Path) -> String {
    format!("/api/file-view?path={}", quote(&p.to_string_lossy()))
}

pub async fn file_view(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    blocking(move || {
        app.with_guard(|g| {
            let resolved = g.resolve(q.get("path").map(String::as_str).or(Some("")), Perm::Read, false)?.path;
            let entry = g.folders.match_entry(&resolved).cloned();
            let can = |p: Perm| entry.as_ref().is_some_and(|e| e.grants(p));
            let meta = std::fs::metadata(&resolved).ok().filter(|m| m.is_file()).ok_or_else(|| ApiError::bad("not a file"))?;
            let Some(kind) = file_view_kind(&resolved) else { return Err(ApiError::bad("this file type has no viewer page")) };
            let qp = quote(&resolved.to_string_lossy());
            let (prev, next) = neighbours(g, &resolved);
            let full = kind == "image" && q.get("full").map(String::as_str) == Some("1");
            let keep = if full { "&amp;full=1" } else { "" };
            let step = |t: &Option<PathBuf>, label: &str, title: &str| match t {
                None => format!("<a class=\"off\" aria-disabled=\"true\">{label}</a>"),
                Some(t) => format!(
                    "<a href=\"{}{keep}\" title=\"{title}: {}\">{label}</a>",
                    view_url(t),
                    escape(&t.file_name().unwrap_or_default().to_string_lossy())
                ),
            };
            let nav = if prev.is_some() || next.is_some() { step(&prev, "&#9664;", "Previous") + &step(&next, "&#9654;", "Next") } else { String::new() };
            let path_attr = escape(&resolved.to_string_lossy());
            let delete = if can(Perm::Delete) {
                format!("<form method=\"post\" action=\"/api/file-view/delete\"><input type=\"hidden\" name=\"path\" value=\"{path_attr}\"><button type=\"submit\" title=\"Move to the trash can\">Delete</button></form>")
            } else {
                String::new()
            };
            let ext = suffix(&resolved);
            let heic = [".heic", ".heif"].contains(&ext.as_str());
            let rotatable = (TAG_ROTATE_EXT.contains(&ext.as_str()) && on_path("exiftool")) || (PIXEL_ROTATE_EXT.contains(&ext.as_str()) && (!heic || on_path("heif-dec")));
            let rotate = if kind == "image" && can(Perm::Write) && rotatable {
                [("left", "&#8634;"), ("right", "&#8635;")]
                    .iter()
                    .map(|(d, sym)| format!("<form method=\"post\" action=\"/api/file-view/rotate\"><input type=\"hidden\" name=\"path\" value=\"{path_attr}\"><input type=\"hidden\" name=\"direction\" value=\"{d}\"><button type=\"submit\" class=\"plain\" title=\"Rotate {d}\">{sym}</button></form>"))
                    .collect()
            } else {
                String::new()
            };
            let raw = format!("/api/raw?path={qp}");
            let mut cls = "";
            let mut size_toggle = String::new();
            let mut small = true;
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            let body = match kind {
                "image" => {
                    // Fit mode shows a screen-sized copy (cached) of a big photo, not the original.
                    small = full || meta.len() < 1_500_000 || ext == ".gif" || ext == ".svg";
                    let shown = if small { raw.clone() } else { format!("/api/thumb?dim=1600&path={qp}&v={mtime}") };
                    cls = if full { "media full" } else { "media" };
                    size_toggle = format!(
                        "<a href=\"{}{}\" title=\"{}\">{}</a>",
                        view_url(&resolved),
                        if full { "" } else { "&amp;full=1" },
                        if full { "Fit the photo to the screen" } else { "Show the photo at its own size" },
                        if full { "Fit" } else { "Full size" }
                    );
                    format!("<img src=\"{shown}\" data-raw=\"{raw}\" alt=\"\">")
                }
                "video" => {
                    cls = "media";
                    format!("<video src=\"{raw}\" controls></video>")
                }
                "audio" => {
                    cls = "media";
                    format!("<audio src=\"{raw}\" controls></audio>")
                }
                "pdf" => format!("<object data=\"{raw}\" type=\"application/pdf\"><p class=\"note\">This browser cannot show PDFs inline. Use Download.</p></object>"),
                "document" => format!("<object data=\"/api/odf-preview?path={qp}\" type=\"application/pdf\"><iframe src=\"/api/anydoc-preview?path={qp}\" title=\"Text preview\"></iframe></object>"),
                "markdown" => format!("<iframe src=\"/api/md-preview?path={qp}\" title=\"Rendered Markdown\"></iframe>"),
                "html" => format!("<iframe src=\"/api/html-preview?path={qp}\" title=\"HTML preview\"></iframe>"),
                _ => match read_text_file(&app, g, Some(&resolved.to_string_lossy()), None, "preview") {
                    Ok((_, text)) => code_table(&resolved.file_name().unwrap_or_default().to_string_lossy(), &text),
                    // Too large or binary: the page still opens, with Download in its header.
                    Err(e) => format!("<p class=\"note\">{}. Use Download.</p>", escape(&e.message)),
                },
            };
            let nonce = if kind == "image" && !small { crate::api::pages::token_urlsafe(12) } else { String::new() };
            let script = if nonce.is_empty() { String::new() } else { format!("<script nonce=\"{nonce}\">{IMG_FALLBACK_JS}</script>") };
            let name = escape(&resolved.file_name().unwrap_or_default().to_string_lossy());
            let parent = quote(&resolved.parent().unwrap_or(Path::new("/")).to_string_lossy());
            let sel = quote(&resolved.file_name().unwrap_or_default().to_string_lossy());
            let doc = format!(
                "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{name}</title><style>{HOUSE_TOKENS}{FILE_VIEW_STYLE_TAIL}</style></head><body><header>{nav}<b title=\"{path_attr}\">{name}</b><small>{}</small><a href=\"/?path={parent}&amp;select={sel}\">Show in folder</a>{size_toggle}<a href=\"{raw}&amp;download=1\" download>Download</a>{rotate}{delete}</header><main class=\"{cls}\">{body}</main>{script}</body></html>",
                size_label(meta.len())
            );
            let csp = if nonce.is_empty() { FILE_VIEW_CSP.to_string() } else { format!("{FILE_VIEW_CSP}; script-src 'nonce-{nonce}'") };
            let mut r = doc.into_response();
            r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
            r.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_str(&csp).unwrap());
            Ok(r)
        })
    })
    .await
}

fn see_other(url: &str) -> Response {
    let mut r = (StatusCode::SEE_OTHER, format!("<!doctype html>\n<html lang=en>\n<title>Redirecting...</title>\n<h1>Redirecting...</h1>\n<p>You should be redirected automatically to the target URL: <a href=\"{0}\">{0}</a>. If not, click the link.\n", escape(url))).into_response();
    r.headers_mut().insert(header::LOCATION, HeaderValue::from_str(url).unwrap_or(HeaderValue::from_static("/")));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    r
}

fn form(bytes: &Bytes) -> HashMap<String, String> {
    serde_urlencoded::from_bytes(bytes).unwrap_or_default()
}

/// The viewer's Delete button: always the trash, then on to the next file (or the previous, or the folder).
pub async fn delete(State(app): State<Arc<App>>, bytes: Bytes) -> ApiResult<Response> {
    let f = form(&bytes);
    blocking(move || {
        let (src, url, tid) = app.with_guard(|g| -> ApiResult<(PathBuf, String, String)> {
            let src = source(g, Some(&json!(f.get("path").cloned().unwrap_or_default())), Perm::Delete)?;
            if real_dir(&src) {
                return Err(ApiError::bad("not a file"));
            }
            let (prev, next) = neighbours(g, &src);
            let (dir, name) = open_parent(g, &src)?;
            let tid = move_to_trash(&app, dir.as_fd(), &name, &src, false)?;
            let url = match next.or(prev) {
                Some(t) => view_url(&t),
                None => format!("/?path={}", quote(&src.parent().unwrap_or(Path::new("/")).to_string_lossy())),
            };
            Ok((src, url, tid))
        })?;
        let dropped = state_paths_changed(&app, &src.to_string_lossy(), None);
        crate::api::trash::note_bookmarks(&app, &tid, dropped);
        Ok(see_other(&url))
    })
    .await
}

/// The viewer's Rotate buttons.
pub async fn rotate(State(app): State<Arc<App>>, bytes: Bytes) -> Response {
    let f = form(&bytes);
    let a = app.clone();
    let r = blocking(move || {
        a.with_guard(|g| {
            let resolved = g.resolve(Some(f.get("path").map(String::as_str).unwrap_or("")), Perm::Write, false)?.path;
            let direction = f.get("direction").cloned().unwrap_or_else(|| "right".into());
            rotate_core(&a, g, &resolved, &direction)?;
            Ok(view_url(&resolved))
        })
    })
    .await;
    match r {
        Ok(url) => see_other(&url),
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod natural_tests {
    use super::{natural_parts, natural_parts_cmp, within_highlight_limit};

    #[test]
    fn names_sort_with_numbers_as_numbers() {
        let mut v = vec!["img10.jpg", "IMG2.jpg", "img1.jpg", "img02b.jpg", "a.jpg"];
        v.sort_by(|a, b| natural_parts_cmp(&natural_parts(a), &natural_parts(b)));
        assert_eq!(v, ["a.jpg", "img1.jpg", "IMG2.jpg", "img02b.jpg", "img10.jpg"]);
    }

    #[test]
    fn the_highlight_limit_counts_characters() {
        let max = *crate::api::text::HIGHLIGHT_MAX_BYTES;
        assert!(within_highlight_limit(&"a".repeat(max)));
        assert!(!within_highlight_limit(&"a".repeat(max + 1)));
        // Over the limit in bytes, within it in characters.
        assert!(within_highlight_limit(&"é".repeat(max)));
    }
}
