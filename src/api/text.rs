//! Text previews: `/api/highlight` (and, as they are ported, the Markdown and HTML previews). Everything reads through
//! `read_text_file`: the checked open file, the preview size limit, the binary check and Redact secrets.
//!
//! Highlighting is syntect with bat's syntax set (two-face). Its scopes are mapped onto the Pygments short classes the
//! page styles (`t-k`, `t-s2`, `t-c1`, `t-nf`, ...), so the page is unchanged; the token boundaries are syntect's own.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

use crate::api::ok;
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::fsops;
use crate::security::paths::{open_checked, Guard, Want};
use crate::security::redact::redact_text;

pub(crate) static HIGHLIGHT_MAX_BYTES: LazyLock<usize> =
    LazyLock::new(|| std::env::var("PCMANFM_HIGHLIGHT_MAX_KB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(256) * 1024);
/// A pathological file cannot hold a worker: past this, the page shows plain text.
const HIGHLIGHT_SECONDS: f64 = 5.0;
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// read_text_file(): the checked file's text (UTF-8, damaged bytes replaced), masked when it is a secret file while
/// Redact secrets is on. 400 not a file / wrong type, 413 over the preview limit, 415 binary.
pub fn read_text_file(app: &App, g: &Guard, raw: Option<&str>, extensions: Option<&[&str]>, what: &str) -> ApiResult<(PathBuf, String)> {
    let resolved = g.resolve(raw.or(Some("")), Perm::Read, false)?.path;
    if !resolved.is_file() {
        return Err(ApiError::bad("not a file"));
    }
    if let Some(exts) = extensions {
        if !exts.contains(&suffix(&resolved).as_str()) {
            return Err(ApiError::bad(format!("this file type has no {what}")));
        }
    }
    let fd = open_checked(g.folders, &resolved, Want::File)?;
    let st = rustix::fs::fstat(&fd)?;
    if fsops::file_type(&st) != rustix::fs::FileType::RegularFile {
        return Err(ApiError::new(StatusCode::CONFLICT, "the path changed while it was being opened; try again"));
    }
    let limit = app.settings.max_preview_bytes;
    if st.st_size > limit {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, format!("file too large to {what} ({} bytes, limit {limit})", st.st_size)));
    }
    let mut data = Vec::with_capacity(st.st_size as usize);
    std::fs::File::from(fd).take(limit as u64 + 1).read_to_end(&mut data)?;
    if data[..data.len().min(8192)].contains(&0) {
        return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "binary file"));
    }
    let text = String::from_utf8_lossy(&data).into_owned();
    // The code colours, Markdown, HTML and file-view pages are fed from here: each must mask a secret file too.
    let text = if g.is_secret_file(&resolved) { redact_text(&text) } else { text };
    Ok((resolved, text))
}

/// Path.suffix, lower-cased.
pub fn suffix(p: &Path) -> String {
    let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let t = n.trim_start_matches('.');
    t.rfind('.').map(|i| t[i..].to_lowercase()).unwrap_or_default()
}

pub(crate) fn syntax_for(name: &str) -> Option<&'static SyntaxReference> {
    let p = Path::new(name);
    if [".txt", ".log", ".csv", ".tsv"].contains(&suffix(p).as_str()) {
        return None;
    }
    let ss = &*SYNTAXES;
    // By the whole name first (Makefile, Dockerfile, .bashrc), then by extension: like Pygments, never by content.
    let ext = p.extension().map(|e| e.to_string_lossy().into_owned());
    let found = ss
        .find_syntax_by_extension(name)
        .or_else(|| ext.as_deref().and_then(|e| ss.find_syntax_by_extension(e).or_else(|| ss.find_syntax_by_extension(&e.to_lowercase()))));
    found.filter(|s| s.name != "Plain Text")
}

/// The name the page shows, in Pygments' words where they differ.
fn language_name(s: &SyntaxReference) -> String {
    match s.name.as_str() {
        "Bourne Again Shell (bash)" => "Bash".into(),
        "JavaScript (Babel)" => "JavaScript".into(),
        "Dockerfile" => "Docker".into(),
        n => n.split(" (").next().unwrap_or(n).to_string(),
    }
}

/// The Pygments short class for one scope, or None to let the scope around it decide.
fn class_of(s: &str) -> Option<&'static str> {
    let is = |p: &str| s == p || s.starts_with(&format!("{p}."));
    Some(if is("invalid") {
        "err"
    } else if is("meta.annotation") || is("variable.annotation") || is("meta.decorator") {
        "nd"
    } else if is("punctuation.definition") || is("meta") || is("source") || is("text") {
        return None; // a quote belongs to its string, a // to its comment
    } else if is("comment.line") {
        "c1"
    } else if is("comment.block.documentation") {
        "sd"
    } else if is("comment") {
        "cm"
    } else if is("constant.character.escape") {
        "se"
    } else if is("string.regexp") {
        "sr"
    } else if is("string.quoted.single") {
        "s1"
    } else if is("string.quoted.double") {
        "s2"
    } else if is("string") {
        "s"
    } else if is("constant.numeric.float") {
        "mf"
    } else if s.starts_with("constant.numeric") && s.contains("hex") {
        "mh"
    } else if is("constant.numeric") {
        "mi"
    } else if is("constant.language") {
        "kc"
    } else if is("keyword.operator.word") || is("keyword.operator.logical") && s.contains("python") {
        "ow"
    } else if is("keyword.operator") {
        "o"
    } else if is("keyword.control.import") {
        "kn"
    } else if is("storage.type") && !(s.contains(".function") || s.contains(".class")) {
        "kt"
    } else if is("storage.modifier") {
        "kd"
    } else if is("keyword") || is("storage") {
        "k"
    } else if is("meta.decorator") || is("entity.name.function.decorator") || is("punctuation.definition.annotation") {
        "nd"
    } else if is("entity.name.exception") {
        "ne"
    } else if is("entity.name.function") {
        "nf"
    } else if is("entity.name.class") || is("entity.name.type") || is("entity.name.struct") || is("entity.name.enum") || is("entity.name.trait") {
        "nc"
    } else if is("support.function") || is("support.type") || is("support.class") {
        "nb"
    } else if is("entity.name.tag") {
        "nt"
    } else if is("entity.other.attribute-name") {
        "na"
    } else if is("variable.language") {
        "bp"
    } else if is("variable.other") && ["shell", "php", "perl", "makefile"].iter().any(|l| s.ends_with(l)) {
        "nv"
    } else if is("variable") || is("entity.name") {
        "n"
    } else if is("punctuation") {
        "p"
    } else if is("markup.heading") {
        "gh"
    } else {
        return None;
    })
}

/// Pygments colours a whole string, number, comment or decorator as one token: its dots and quotes included.
fn whole(c: &str) -> bool {
    ["s", "m", "c"].iter().any(|p| c.starts_with(p)) || c == "nd" || c == "err"
}

fn class_for(stack: &ScopeStack, memo: &mut HashMap<Scope, Option<&'static str>>) -> &'static str {
    let mut first = None;
    for sc in stack.as_slice().iter().rev() {
        let Some(c) = *memo.entry(*sc).or_insert_with(|| class_of(&sc.build_string())) else { continue };
        match first {
            None if whole(c) => return c,
            None => first = Some(c),
            Some(_) if whole(c) => return c,
            Some(_) => {}
        }
    }
    first.unwrap_or("")
}

pub(crate) type Lines = Vec<Vec<(String, String)>>;

fn push(lines: &mut Lines, cls: &str, value: &str) {
    for (i, part) in value.split('\n').enumerate() {
        if i > 0 {
            lines.push(Vec::new());
        }
        if part.is_empty() {
            continue;
        }
        let line = lines.last_mut().unwrap();
        match line.last_mut() {
            Some((c, t)) if c == cls => t.push_str(part),
            _ => line.push((cls.to_string(), part.to_string())),
        }
    }
}

/// [[class, text], ...] per line, split exactly like the page's text.split('\n'); None when the parse fails or runs
/// out of time.
pub(crate) fn tokenize(syntax: &SyntaxReference, text: &str) -> Option<Lines> {
    let deadline = Instant::now() + Duration::from_secs_f64(HIGHLIGHT_SECONDS);
    let mut state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let mut memo = HashMap::new();
    let mut lines: Lines = vec![Vec::new()];
    for line in LinesWithEndings::from(text) {
        if Instant::now() > deadline {
            return None;
        }
        let ops = state.parse_line(line, &SYNTAXES).ok()?;
        let mut pos = 0;
        for (i, op) in ops {
            let i = i.min(line.len());
            if i > pos {
                push(&mut lines, class_for(&stack, &mut memo), &line[pos..i]);
                pos = i;
            }
            stack.apply(&op).ok()?;
        }
        if pos < line.len() {
            push(&mut lines, class_for(&stack, &mut memo), &line[pos..]);
        }
    }
    Some(lines)
}

pub async fn highlight(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    blocking(move || {
        app.with_guard(|g| {
            let (resolved, text) = read_text_file(&app, g, q.get("path").map(String::as_str), None, "highlight")?;
            if text.len() > *HIGHLIGHT_MAX_BYTES && text.chars().count() > *HIGHLIGHT_MAX_BYTES {
                return Ok(ok(json!({"language": null, "lines": [], "too_large": true})));
            }
            let name = resolved.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let plain = || ok(json!({"language": null, "lines": []}));
            let Some(syntax) = syntax_for(&name) else { return Ok(plain()) };
            let Some(lines) = tokenize(syntax, &text) else { return Ok(plain()) };
            // Colours on the wrong characters are worse than none.
            let same = lines.len() == text.split('\n').count() && lines.iter().zip(text.split('\n')).all(|(l, t)| l.iter().map(|p| p.1.as_str()).collect::<String>() == t);
            if !same {
                return Ok(plain());
            }
            let lines: Vec<Value> = lines.into_iter().map(|l| Value::Array(l.into_iter().map(|(c, t)| json!([c, t])).collect())).collect();
            Ok(ok(json!({"language": language_name(syntax), "lines": lines})))
        })
    })
    .await
}

// ---------------------------------------------------------------- Markdown and HTML previews

pub const MARKDOWN_EXT: &[&str] = &[".md", ".markdown", ".mdown", ".mkd"];
pub const HTML_EXT: &[&str] = &[".html", ".htm"];
static RENDER_MAX_CHARS: LazyLock<usize> =
    LazyLock::new(|| std::env::var("PCMANFM_RENDER_MAX_KB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(512) * 1024);

/// html.escape(s, quote=True)
pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#x27;"),
            c => o.push(c),
        }
    }
    o
}

/// html.unescape(), for the entities a URL carries.
fn unescape(s: &str) -> String {
    static ENT: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"&(#[0-9]+|#[xX][0-9a-fA-F]+|[a-zA-Z]+);?").unwrap());
    ENT.replace_all(s, |c: &regex::Captures| {
        let e = &c[1];
        // Python gives U+FFFD for a NUL, a surrogate or a number past Unicode (a NUL was let through into a URL).
        let num = |n: Option<u32>| Some(n.filter(|&n| n != 0).and_then(char::from_u32).unwrap_or('\u{fffd}'));
        let ch = if let Some(h) = e.strip_prefix("#x").or_else(|| e.strip_prefix("#X")) {
            num(u32::from_str_radix(h, 16).ok())
        } else if let Some(d) = e.strip_prefix('#') {
            num(d.parse().ok())
        } else {
            match e {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => None,
            }
        };
        ch.map(String::from).unwrap_or_else(|| c[0].to_string())
    })
    .into_owned()
}

/// urllib.parse.quote(s): everything but letters, digits, "_.-~" and "/" as %XX of its UTF-8 bytes.
pub fn quote(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// urllib.parse.unquote(s): %XX decoded as UTF-8, damaged sequences replaced.
fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        // Two hex digits exactly: from_str_radix also took a sign, so "%+f" decoded to a byte Python leaves alone.
        if b[i] == b'%' && i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Path.resolve() (not strict): links followed as far as the path exists, ".." applied after.
fn resolve_loose(p: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) if parent != p => resolve_loose(parent).join(name),
        _ => match p.parent() {
            // the last part is ".." or "."
            Some(parent) => {
                let base = resolve_loose(parent);
                if p.ends_with("..") {
                    base.parent().map(Path::to_path_buf).unwrap_or(base)
                } else {
                    base
                }
            }
            None => p.to_path_buf(),
        },
    }
}

/// file_view_kind(): what the file-view page shows a file as, or None.
pub fn file_view_kind(p: &Path) -> Option<&'static str> {
    let ext = suffix(p);
    if MARKDOWN_EXT.contains(&ext.as_str()) {
        return Some("markdown");
    }
    if HTML_EXT.contains(&ext.as_str()) {
        return Some("html");
    }
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    crate::security::names::media_kind(&name).filter(|k| ["image", "video", "audio", "pdf", "text", "document"].contains(k))
}

/// Make a rendered document's links work from inside the sandboxed frame: relative images load through /api/raw,
/// relative links open in the file-view page (a folder in the file manager), every link opens in a new tab.
pub fn rewrite_links(g: &Guard, html: &str, source: &Path) -> String {
    static ATTR: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(<(?:a|img|video|audio|source)\b[^>]*?\s)(href|src)=(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).unwrap()
    });
    static SCHEME: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)^(?:[a-z][a-z0-9+.-]*:|//|#)").unwrap());
    static SAFE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)^(?:https?:|mailto:|data:image/|#)").unwrap());
    let parent = source.parent().unwrap_or(Path::new("/"));
    ATTR.replace_all(html, |m: &regex::Captures| {
        let head = &m[1];
        let attr = m[2].to_lowercase();
        let value = unescape(m.get(3).or(m.get(4)).or(m.get(5)).map_or("", |v| v.as_str()));
        let is_link = attr == "href";
        let mut extra = if is_link { " target=\"_blank\" rel=\"noopener noreferrer\"" } else { "" };
        if SCHEME.is_match(&value) {
            let value = if SAFE.is_match(&value) { value } else { "#".into() }; // javascript:, file:, ...
            if value.starts_with('#') {
                extra = "";
            }
            return format!("{head}{attr}=\"{}\"{extra}", escape(&value));
        }
        let (rel, frag) = value.split_once('#').unwrap_or((&value, ""));
        let rel = unquote(rel.split('?').next().unwrap_or("")); // Markdown writes a space as %20
        let target = resolve_loose(&parent.join(&rel));
        if rel.is_empty() || !g.path_allowed(&target, Perm::Read) {
            return format!("{head}{attr}=\"#\"");
        }
        // One stat per link: is_dir() twice and is_file() once stat'ed the same target three times.
        let meta = std::fs::metadata(&target).ok();
        let (dir, file) = (meta.as_ref().is_some_and(|m| m.is_dir()), meta.as_ref().is_some_and(|m| m.is_file()));
        let mut url = if is_link && dir {
            format!("/?path={}", quote(&target.to_string_lossy()))
        } else if dir {
            return format!("{head}{attr}=\"#\"");
        } else {
            let route = if is_link && file && file_view_kind(&target).is_some() { "/api/file-view" } else { "/api/raw" };
            format!("{route}?path={}", quote(&target.to_string_lossy()))
        };
        if !frag.is_empty() {
            url.push('#');
            url.push_str(&quote(frag));
        }
        format!("{head}{attr}=\"{}\"{extra}", escape(&url))
    })
    .into_owned()
}

/// Python-Markdown's toc slugify: ASCII (accents dropped), word characters, spaces and hyphens, lower case.
fn slugify(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let ascii: String = text.nfkd().filter(char::is_ascii).collect();
    let kept: String = ascii.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || c.is_whitespace() || *c == '-').collect();
    let lower = kept.trim().to_lowercase();
    static SEP: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"[-\s]+").unwrap());
    SEP.replace_all(&lower, "-").into_owned()
}

/// Markdown with tables, footnotes, definition lists and heading ids (Python-Markdown's "extra" and "toc").
pub fn render_markdown(g: &Guard, text: &str, source: &Path) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    let opts = Options::ENABLE_TABLES | Options::ENABLE_FOOTNOTES | Options::ENABLE_DEFINITION_LIST | Options::ENABLE_HEADING_ATTRIBUTES;
    let mut events: Vec<Event> = Parser::new_ext(text, opts).collect();
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut i = 0;
    while i < events.len() {
        if let Event::Start(Tag::Heading { id: None, .. }) = &events[i] {
            let mut words = String::new();
            let mut j = i + 1;
            while j < events.len() && !matches!(events[j], Event::End(TagEnd::Heading(_))) {
                if let Event::Text(t) | Event::Code(t) = &events[j] {
                    words.push_str(t);
                }
                j += 1;
            }
            let base = slugify(&words);
            let n = used.entry(base.clone()).or_insert(0);
            let id = if *n == 0 { base.clone() } else { format!("{base}_{n}") };
            *n += 1;
            if let Event::Start(Tag::Heading { id: slot, .. }) = &mut events[i] {
                *slot = Some(id.into());
            }
        }
        i += 1;
    }
    // Footnotes as Python-Markdown lays them out: numbered in the order they are defined, gathered at the end, each
    // with a link back to where it was referred to.
    let mut defs: Vec<(String, Vec<Event>)> = Vec::new();
    let mut body: Vec<Event> = Vec::new();
    let mut it = events.into_iter();
    while let Some(ev) = it.next() {
        if let Event::Start(Tag::FootnoteDefinition(label)) = ev {
            let mut inner = Vec::new();
            let mut depth = 0;
            for e in it.by_ref() {
                match &e {
                    Event::Start(Tag::FootnoteDefinition(_)) => depth += 1,
                    Event::End(TagEnd::FootnoteDefinition) if depth == 0 => break,
                    Event::End(TagEnd::FootnoteDefinition) => depth -= 1,
                    _ => {}
                }
                inner.push(e);
            }
            defs.push((label.to_string(), inner));
        } else {
            body.push(ev);
        }
    }
    let number: HashMap<String, usize> = defs.iter().enumerate().map(|(i, (l, _))| (l.clone(), i + 1)).collect();
    let mut refs_seen: HashMap<String, usize> = HashMap::new();
    let body: Vec<Event> = body
        .into_iter()
        .map(|e| match e {
            Event::FootnoteReference(label) => match number.get(label.as_ref()) {
                Some(n) => {
                    let l = escape(&label);
                    let k = refs_seen.entry(label.to_string()).or_insert(0);
                    *k += 1;
                    let rid = if *k == 1 { format!("fnref:{l}") } else { format!("fnref{k}:{l}") };
                    Event::Html(format!("<sup id=\"{rid}\"><a class=\"footnote-ref\" href=\"#fn:{l}\">{n}</a></sup>").into())
                }
                None => Event::Text(format!("[^{label}]").into()),
            },
            e => e,
        })
        .collect();
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, body.into_iter());
    if !defs.is_empty() {
        html.push_str("<div class=\"footnote\">\n<hr />\n<ol>\n");
        for (i, (label, inner)) in defs.into_iter().enumerate() {
            let l = escape(&label);
            let mut item = String::new();
            pulldown_cmark::html::push_html(&mut item, inner.into_iter());
            let back = format!("&#160;<a class=\"footnote-backref\" href=\"#fnref:{l}\" title=\"Jump back to footnote {} in the text\">&#8617;</a>", i + 1);
            let item = match item.trim_end().strip_suffix("</p>") {
                Some(head) => format!("{head}{back}</p>\n"),
                None => format!("{item}<p>{back}</p>\n"),
            };
            html.push_str(&format!("<li id=\"fn:{l}\">\n{item}</li>\n"));
        }
        html.push_str("</ol>\n</div>");
    }
    rewrite_links(g, &html, source)
}

fn preview_response(doc: String) -> Response {
    let mut r = doc.into_response();
    let h = r.headers_mut();
    h.insert(axum::http::header::CONTENT_TYPE, axum::http::HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(axum::http::header::CONTENT_SECURITY_POLICY, axum::http::HeaderValue::from_static(crate::api::styles::PREVIEW_CSP));
    r
}

pub async fn md_preview(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    blocking(move || {
        app.with_guard(|g| {
            let (resolved, text) = read_text_file(&app, g, q.get("path").map(String::as_str), Some(MARKDOWN_EXT), "preview")?;
            let body = if text.chars().count() > *RENDER_MAX_CHARS {
                format!("<p><em>This file is large, so it is shown as plain text.</em></p><pre>{}</pre>", escape(&text))
            } else {
                render_markdown(g, &text, &resolved)
            };
            let name = resolved.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            Ok(preview_response(format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{}</title><style>{}</style></head><body>{body}</body></html>",
                escape(&name),
                crate::api::styles::PREVIEW_STYLE
            )))
        })
    })
    .await
}

pub async fn html_preview(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    blocking(move || {
        app.with_guard(|g| {
            let (resolved, text) = read_text_file(&app, g, q.get("path").map(String::as_str), Some(HTML_EXT), "preview")?;
            g.block_if_secret(&resolved, "HTML preview")?; // rendered markup cannot be masked line by line
            // The file's own markup, links fixed up; safe only because of the sandbox.
            Ok(preview_response(rewrite_links(g, &text, &resolved)))
        })
    })
    .await
}

#[cfg(test)]
mod url_tests {
    use super::{escape, quote, unescape, unquote};

    #[test]
    fn unquote_takes_two_hex_digits_only() {
        assert_eq!(unquote("a%20b"), "a b");
        assert_eq!(unquote("%C3%A9"), "é");
        assert_eq!(unquote("%+f"), "%+f");
        assert_eq!(unquote("%-1x"), "%-1x");
        assert_eq!(unquote("100%"), "100%");
        assert_eq!(unquote("%4"), "%4");
        assert_eq!(unquote("%zz"), "%zz");
    }

    #[test]
    fn unescape_turns_bad_numbers_into_the_replacement_character() {
        assert_eq!(unescape("a&amp;b&lt;&#65;&#x42;"), "a&b<AB");
        assert_eq!(unescape("&#0;"), "\u{fffd}");
        assert_eq!(unescape("&#xD800;"), "\u{fffd}");
        assert_eq!(unescape("&#x110000;"), "\u{fffd}");
        assert_eq!(unescape("&bogus;"), "&bogus;");
    }

    #[test]
    fn quote_and_escape_round() {
        assert_eq!(quote("/a b/é"), "/a%20b/%C3%A9");
        assert_eq!(unquote(&quote("/x y/ü?#")), "/x y/ü?#");
        assert_eq!(escape("<a href=\"x\">'&'</a>"), "&lt;a href=&quot;x&quot;&gt;&#x27;&amp;&#x27;&lt;/a&gt;");
    }
}
