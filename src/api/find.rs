//! Find Files (Advanced): `/api/find`. Filters on name, content (plain files, PDFs and office documents), extension,
//! type, size and date; a file or folder must pass all of them. Streams one JSON object per line with `stream=1`.
//!
//! Content is read from the walk's folder descriptor with O_NOFOLLOW: a link is never read through. (The Python
//! edition opens the path, which follows a link; a link to a file outside the allowlist would be searched there.)

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use axum::extract::{Query, State};
use axum::response::Response;
use fancy_regex::{Regex, RegexBuilder};
use rustix::fs::{FileType, Mode, OFlags};
use serde_json::{json, Value};

use crate::api::{ok, py_dumps};
use crate::app::{blocking, heavy_owned, App};
use crate::error::{ApiError, ApiResult};
use crate::security::guards::py_json_str;
use crate::security::paths::Guard;

use super::search::{entry_info_path, glob_regex, py_splitlines, py_strip_cut, search_roots, Cancel, Scan, Summary};

fn env_num<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

static MAX_FIND_RESULTS: LazyLock<usize> = LazyLock::new(|| env_num("PCMANFM_MAX_FIND_RESULTS", 5000));
static MAX_FIND_SECONDS: LazyLock<f64> = LazyLock::new(|| env_num("PCMANFM_MAX_FIND_SECONDS", 60.0));
static MAX_FIND_ENTRIES: LazyLock<i64> = LazyLock::new(|| env_num("PCMANFM_MAX_FIND_ENTRIES", 500_000));
const MAX_GITIGNORE_BYTES: u64 = 1024 * 1024;
static MAX_FIND_FILE_BYTES: LazyLock<u64> = LazyLock::new(|| env_num("PCMANFM_MAX_FIND_FILE_BYTES", 32 * 1024 * 1024));
static MAX_FIND_TOTAL_BYTES: LazyLock<u64> = LazyLock::new(|| env_num("PCMANFM_MAX_FIND_TOTAL_BYTES", 4u64 * 1024 * 1024 * 1024));

/// The XML parts holding an office document's text (an empty list: every PowerPoint slide).
const DOC_ZIPS: &[(&str, &[&str])] = &[(".docx", &["word/document.xml"]), (".odt", &["content.xml"]), (".ods", &["content.xml"]),
                                       (".odp", &["content.xml"]), (".xlsx", &["xl/sharedStrings.xml"]), (".pptx", &[])];

/// The query, as werkzeug's MultiDict reads it: repeated keys kept, the first one winning for a single value.
struct Args(Vec<(String, String)>);

impl Args {
    fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
    fn get_list(&self, k: &str) -> Vec<&str> {
        self.0.iter().filter(|(a, _)| a == k).map(|(_, v)| v.as_str()).collect()
    }
    fn flag(&self, k: &str, default: bool) -> bool {
        self.get(k).map_or(default, |v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
    }
    /// A comma- or space-separated value as a list of lowercase words.
    fn list(&self, k: &str) -> Vec<String> {
        split_words(&self.get(k).unwrap_or("").to_lowercase()).into_iter().take(200).collect()
    }
    fn number(&self, k: &str) -> ApiResult<Option<f64>> {
        let raw = self.get(k).unwrap_or("").trim();
        if raw.is_empty() {
            return Ok(None);
        }
        py_float(raw).map(Some).ok_or_else(|| ApiError::bad(format!("invalid {k}")))
    }
    fn day(&self, k: &str, end: bool) -> ApiResult<Option<f64>> {
        let raw = self.get(k).unwrap_or("").trim();
        if raw.is_empty() {
            return Ok(None);
        }
        let t = from_iso(raw).ok_or_else(|| ApiError::bad(format!("invalid {k}")))?;
        Ok(Some(t + if end && raw.chars().count() <= 10 { 86400.0 } else { 0.0 }))
    }
}

fn split_words(s: &str) -> Vec<String> {
    s.split(|c: char| c == ',' || c.is_whitespace()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// float(): also "1e3", "inf", "nan" and digits grouped with "_".
pub fn py_float(raw: &str) -> Option<f64> {
    let t = raw.trim();
    if t.starts_with('_') || t.ends_with('_') || t.contains("__") {
        return None;
    }
    let t = t.replace('_', "");
    match t.to_lowercase().trim_start_matches(['+', '-']) {
        "inf" | "infinity" | "nan" => {}
        x if x.chars().any(|c| c.is_ascii_alphabetic() && c != 'e') => return None,
        _ => {}
    }
    t.parse().ok()
}

/// datetime.fromisoformat(raw).timestamp(): a time without a zone is local time.
fn from_iso(raw: &str) -> Option<f64> {
    use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone};
    // The shapes fromisoformat() takes: a four-digit year, two-digit fields, an hour alone allowed.
    static SHAPE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(?:\d{8}|\d{4}-\d{2}-\d{2}(?:[T ]\d{2}(?::\d{2}(?::\d{2}(?:\.\d{1,6})?)?)?(?:Z|[+-]\d{2}:\d{2})?)?)$").unwrap()
    });
    if !SHAPE.is_match(raw) {
        return None;
    }
    let mut raw = raw.strip_suffix('Z').map(|r| format!("{r}+00:00")).unwrap_or_else(|| raw.to_string());
    // "2025-06-20T10" (an hour alone) as "2025-06-20T10:00".
    static HOUR: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^(\d{4}-\d{2}-\d{2}[T ]\d{2})([+-]\d{2}:\d{2})?$").unwrap());
    if let Some(c) = HOUR.captures(&raw.clone()) {
        raw = format!("{}:00{}", &c[1], c.get(2).map_or("", |m| m.as_str()));
    }
    for f in ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%dT%H:%M%:z", "%Y-%m-%d %H:%M%:z"] {
        if let Ok(t) = DateTime::parse_from_str(&raw, f) {
            return Some(t.timestamp_micros() as f64 / 1e6);
        }
    }
    let naive = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(&raw, f).ok())
        .or_else(|| NaiveDate::parse_from_str(&raw, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)))
        .or_else(|| NaiveDate::parse_from_str(&raw, "%Y%m%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)))?;
    let t = Local.from_local_datetime(&naive).earliest()?;
    Some(t.timestamp_micros() as f64 / 1e6)
}

/// repr() of a str, as Python's error messages quote it.
fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

fn find_regex(text: &str, regex: bool, word: bool, case: bool) -> ApiResult<Regex> {
    let mut body = if regex { text.to_string() } else { regex::escape(text) };
    if word {
        body = format!(r"(?<!\w)(?:{body})(?!\w)");
    }
    RegexBuilder::new(&body)
        .case_insensitive(!case)
        .build()
        .map_err(|e| ApiError::bad(format!("invalid pattern {}: {e}", py_repr(text))))
}

enum NameTest {
    Glob(Vec<regex::Regex>),
    Regex(Regex),
    Contains(String),
}

impl NameTest {
    fn hit(&self, n: &str) -> bool {
        match self {
            NameTest::Glob(p) => p.iter().any(|r| r.is_match(n)),
            NameTest::Regex(r) => r.is_match(n).unwrap_or(false),
            NameTest::Contains(s) => n.contains(s.as_str()),
        }
    }
}

#[derive(PartialEq)]
enum Kind {
    Any,
    File,
    Dir,
}

struct FindQuery {
    terms: Vec<Regex>,
    all: bool,
    name: Option<NameTest>,
    name_cs: bool,
    ext: HashSet<String>,
    xext: HashSet<String>,
    kind: Kind,
    min: Option<f64>,
    max: Option<f64>,
    after: Option<f64>,
    before: Option<f64>,
    docs: bool,
}

fn find_query(a: &Args) -> ApiResult<FindQuery> {
    let terms: Vec<&str> = a.get_list("t").into_iter().filter(|t| !t.trim().is_empty()).take(30).collect();
    let (regex, word, case) = (a.flag("regex", false), a.flag("word", false), a.flag("cs", false));
    let name_text = crate::api::search::nfc(a.get("name").unwrap_or("").trim()).into_owned();
    let name_text = name_text.as_str();
    let name_mode = a.get("name_mode").unwrap_or("contains");
    let name_cs = a.flag("name_cs", false);
    let name = if name_text.is_empty() {
        None
    } else {
        let needle = if name_cs { name_text.to_string() } else { name_text.to_lowercase() };
        Some(match name_mode {
            "glob" => NameTest::Glob(split_words(&needle).iter().map(|p| glob_regex(p)).collect()),
            "regex" => NameTest::Regex(find_regex(name_text, true, false, name_cs)?),
            "contains" => NameTest::Contains(needle),
            _ => return Err(ApiError::bad("invalid name_mode")),
        })
    };
    let terms = terms.iter().map(|t| find_regex(t, regex, word, case)).collect::<ApiResult<Vec<_>>>()?;
    let strip = |v: Vec<String>| v.into_iter().map(|e| e.trim_start_matches('.').to_string()).collect::<HashSet<_>>();
    let mut q = FindQuery {
        terms,
        all: a.flag("all", false),
        name,
        name_cs,
        ext: strip(a.list("ext")),
        xext: strip(a.list("xext")),
        kind: Kind::Any,
        min: a.number("min_kb")?,
        max: a.number("max_kb")?,
        after: a.day("after", false)?,
        before: a.day("before", true)?,
        docs: a.flag("docs", false),
    };
    q.kind = match a.get("type").unwrap_or("any") {
        "any" => Kind::Any,
        "file" => Kind::File,
        "dir" => Kind::Dir,
        _ => return Err(ApiError::bad("invalid type")),
    };
    q.min = q.min.map(|v| v * 1024.0);
    q.max = q.max.map(|v| v * 1024.0);
    let any = !q.terms.is_empty() || q.name.is_some() || !q.ext.is_empty() || !q.xext.is_empty() || q.kind != Kind::Any
        || q.min.is_some() || q.max.is_some() || q.after.is_some() || q.before.is_some();
    if !any {
        return Err(ApiError::bad("give at least one filter"));
    }
    Ok(q)
}

/// A .gitignore prune: plain patterns only (`*`, `?`, `[…]`); a `/` inside a pattern anchors it to that file's folder,
/// a trailing `/` means folders only; `!` re-includes are not honoured.
struct GitIgnore {
    root: String,
    cache: std::sync::Mutex<HashMap<String, Arc<Vec<(bool, regex::Regex, bool)>>>>,
}

impl GitIgnore {
    fn rules(&self, folder: &str) -> Arc<Vec<(bool, regex::Regex, bool)>> {
        let mut c = self.cache.lock().unwrap();
        c.entry(folder.to_string())
            .or_insert_with(|| {
                let mut out = Vec::new();
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32 | rustix::fs::OFlags::NONBLOCK.bits() as i32)
                    .open(Path::new(folder).join(".gitignore"));
                if let Ok(f) = file {
                    let mut data = Vec::new();
                    // A .gitignore is a few KB; a huge one (or a device's endless stream) was read whole into memory.
                    if f.take(MAX_GITIGNORE_BYTES).read_to_end(&mut data).is_ok() {
                        for line in py_splitlines(&String::from_utf8_lossy(&data)) {
                            let line = line.trim();
                            if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
                                continue;
                            }
                            let anchored = line.trim_end_matches('/').contains('/');
                            out.push((line.ends_with('/'), glob_regex(line.trim_matches('/')), anchored));
                        }
                    }
                }
                Arc::new(out)
            })
            .clone()
    }

    fn prune(&self, path: &Path, name: &str, is_dir: bool) -> bool {
        let full = path.to_string_lossy();
        let mut folder = parent_text(&full).to_string();
        loop {
            for (only_dir, pat, anchored) in self.rules(&folder).iter() {
                if *only_dir && !is_dir {
                    continue;
                }
                let subject = if *anchored { &full[(folder.len() + 1).min(full.len())..] } else { name };
                if pat.is_match(subject) {
                    return true;
                }
            }
            if folder == self.root || folder.len() <= 1 {
                return false;
            }
            folder = parent_text(&folder).to_string();
        }
    }
}

use std::os::unix::fs::OpenOptionsExt;

/// os.path.dirname()
fn parent_text(p: &str) -> &str {
    let head = &p[..p.rfind('/').map_or(0, |i| i + 1)];
    if !head.is_empty() && head.bytes().any(|b| b != b'/') { head.trim_end_matches('/') } else { head }
}

/// Plain text of a PDF or an office document, or None when it cannot be read (no pdftotext, a damaged file).
pub(crate) fn document_text(fd: OwnedFd, ext: &str) -> Option<String> {
    if ext == ".pdf" {
        // The checked descriptor is pdftotext's input, so it reads what was checked, not the path again.
        // R491: a time limit and an output cap; a PDF that yields more text than a searched file may hold is skipped.
        let args: Vec<std::ffi::OsString> = ["-q", "-enc", "UTF-8", "/dev/stdin", "-"].iter().map(|s| s.into()).collect();
        let out = crate::api::media::run_capture_with("pdftotext", &args, &[], Some(std::fs::File::from(fd)), 30.0,
                                                      *MAX_FIND_FILE_BYTES as usize)?;
        return Some(String::from_utf8_lossy(&out).into_owned());
    }
    let mut z = zip::ZipArchive::new(std::fs::File::from(fd)).ok()?;
    let mut names: Vec<String> = DOC_ZIPS.iter().find(|(e, _)| *e == ext)?.1.iter().map(|s| s.to_string()).collect();
    if names.is_empty() {
        static SLIDE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^ppt/slides/slide\d+\.xml$").unwrap());
        names = z.file_names().filter_map(Result::ok).map(|n| n.into_owned()).filter(|n| SLIDE.is_match(n)).collect();
        names.sort();
    }
    let mut parts = Vec::new();
    let mut left = *MAX_FIND_FILE_BYTES;
    for n in &names {
        // One damaged or missing part (a slide deck with a broken slide) no longer hides the text of all the others.
        let Ok(f) = z.by_name(n) else { continue };
        if f.size() > left {
            continue;
        }
        // The size in the zip's header is the archive's claim: what is read is capped too (a zip bomb inflates past
        // it), and all the parts together stay within one searched file's limit.
        let mut data = Vec::new();
        if f.take(left + 1).read_to_end(&mut data).is_err() || data.len() as u64 > left {
            continue;
        }
        left -= data.len() as u64;
        parts.push(String::from_utf8_lossy(&data).into_owned());
    }
    static ENDS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"</(?:w:p|text:p|text:h|a:p|si|row)>").unwrap());
    static TAGS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"<[^>]+>").unwrap());
    let xml = ENDS.replace_all(&parts.join("\n"), "\n").into_owned();
    let text = TAGS.replace_all(&xml, "").into_owned();
    Some(text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&"))
}

const ENTRY_KEYS: &[&str] = &["name", "path", "is_dir", "size", "mtime", "ctime", "is_link", "broken", "outside", "media"];

/// json.dumps() of a match: entry_info's keys in their own order, then line, text and hits when a term matched.
fn match_line(v: &Value) -> String {
    let mut keys: Vec<&str> = ENTRY_KEYS.to_vec();
    for k in ["line", "text", "hits"] {
        if v.get(k).is_some() {
            keys.push(k);
        }
    }
    let body: Vec<String> = keys.iter().map(|k| format!("{}: {}", py_json_str(k), py_dumps(&v[*k]))).collect();
    format!("{{{}}}\n", body.join(", "))
}

/// Path.suffix, lowercased and without its dot: the last dot, not leading, not trailing.
fn ext_of(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => name[i + 1..].to_lowercase(),
        _ => String::new(),
    }
}

/// _find_events(): `emit` gets each match and returns false when the client has gone.
fn find_events(app: &App, g: &Guard, roots: &[PathBuf], q: &FindQuery, a: &Args, cancel: Option<&Cancel>, mut emit: impl FnMut(Value) -> bool) -> Option<Summary> {
    let xdir: HashSet<String> = a.list("xdir").into_iter().collect();
    let hidden = a.flag("hidden", true);
    let git = (a.flag("gitignore", false) && roots.len() == 1)
        .then(|| GitIgnore { root: roots[0].to_string_lossy().into_owned(), cache: Default::default() });
    let prune = |p: &Path, name: &str, is_dir: bool| -> bool {
        (is_dir && xdir.contains(&name.to_lowercase())) || (!hidden && name.starts_with('.')) || git.as_ref().is_some_and(|gi| gi.prune(p, name, is_dir))
    };
    let mut sum = Summary::default();
    let (mut matches, mut read) = (0usize, 0u64);
    let mut gone = false;
    let scan = Scan { app, guard: g, seconds: Some(*MAX_FIND_SECONDS), entries: Some(*MAX_FIND_ENTRIES), scan: !a.flag("everything", false), cancel, prune: Some(&prune), until: None, readable_only: true };
    let state = scan.run(roots, |f| {
        let ft = FileType::from_raw_mode(f.st.st_mode as _);
        let is_dir = ft == FileType::Directory;
        if (q.kind == Kind::File && is_dir) || (q.kind == Kind::Dir && !is_dir) || (!q.terms.is_empty() && is_dir) {
            return true;
        }
        let name = crate::api::search::nfc(f.name);
        let name = if q.name_cs { name.into_owned() } else { name.to_lowercase() };
        if q.name.as_ref().is_some_and(|t| !t.hit(&name)) {
            return true;
        }
        let ext = ext_of(f.name);
        if is_dir && !q.ext.is_empty() {
            return true;
        }
        if !is_dir && ((!q.ext.is_empty() && !q.ext.contains(&ext)) || q.xext.contains(&ext)) {
            return true;
        }
        let size = f.st.st_size as f64;
        if (q.min.is_some() || q.max.is_some()) && is_dir {
            return true;
        }
        if q.min.is_some_and(|m| size < m) || q.max.is_some_and(|m| size > m) {
            return true;
        }
        let mt = crate::api::files::mtime(f.st);
        if q.after.is_some_and(|t| mt < t) || q.before.is_some_and(|t| mt >= t) {
            return true;
        }
        // The row (an lstat, and a realpath for a link) is built only for a hit: it was built for every file a content
        // search read, matching or not.
        let mut content: Option<(usize, String, u64)> = None;
        if !q.terms.is_empty() {
            if g.is_secret_file(f.path) || f.st.st_size as u64 > *MAX_FIND_FILE_BYTES {
                return true;
            }
            // Only a regular file is read: a link is not followed out of the allowlist.
            if ft != FileType::RegularFile {
                return true;
            }
            let Ok(fd) = rustix::fs::openat(f.dir, f.name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty()) else {
                return true;
            };
            let dotted = format!(".{ext}");
            let doc = q.docs && (dotted == ".pdf" || DOC_ZIPS.iter().any(|(e, _)| *e == dotted));
            let text = if doc {
                match document_text(fd, &dotted) {
                    Some(t) => {
                        read += f.st.st_size as u64;
                        t
                    }
                    None => return true,
                }
            } else {
                // The first 8 KiB decide binary; the rest is read only for text. Read whole first, every large
                // binary file was loaded only to be thrown away.
                let mut file = std::fs::File::from(fd);
                let mut data = Vec::new();
                if (&mut file).take(8192).read_to_end(&mut data).is_err() {
                    return true;
                }
                let binary = data.contains(&0);
                if !binary && file.take(*MAX_FIND_FILE_BYTES + 1 - data.len() as u64).read_to_end(&mut data).is_err() {
                    return true;
                }
                read += data.len() as u64;
                if binary {
                    if read > *MAX_FIND_TOTAL_BYTES {
                        sum.bytes_capped = true;
                        return false;
                    }
                    return true;
                }
                String::from_utf8_lossy(&data).into_owned()
            };
            sum.files_scanned += 1;
            let mut seen = HashSet::new();
            let mut first: Option<(usize, String)> = None;
            let mut count = 0u64;
            for (n, line) in py_splitlines(&text).into_iter().enumerate() {
                for (i, rx) in q.terms.iter().enumerate() {
                    if rx.is_match(line).unwrap_or(false) {
                        seen.insert(i);
                        count += 1;
                        if first.is_none() {
                            first = Some((n + 1, py_strip_cut(line, 300)));
                        }
                    }
                }
            }
            if seen.is_empty() || (q.all && seen.len() < q.terms.len()) {
                if read > *MAX_FIND_TOTAL_BYTES {
                    sum.bytes_capped = true;
                    return false;
                }
                return true;
            }
            let (line, text) = first.unwrap_or_default();
            content = Some((if doc { 0 } else { line }, text, count));
        }
        let Some(mut hit) = entry_info_path(g, f.path) else { return true };
        if let Some((line, text, count)) = content {
            hit["line"] = if line == 0 { Value::Null } else { json!(line) };
            hit["text"] = json!(text);
            hit["hits"] = json!(count);
        }
        matches += 1;
        if !emit(hit) {
            gone = true;
            return false;
        }
        if matches >= *MAX_FIND_RESULTS {
            sum.truncated = true;
            return false;
        }
        if read > *MAX_FIND_TOTAL_BYTES {
            sum.bytes_capped = true;
            return false;
        }
        true
    });
    if gone {
        return None;
    }
    sum.timed_out = state.timed_out || sum.bytes_capped;
    sum.cancelled = state.cancelled;
    Some(sum)
}

pub async fn find(State(app): State<Arc<App>>, Query(raw): Query<Vec<(String, String)>>) -> ApiResult<Response> {
    let args = Arc::new(Args(raw));
    let (a, a2) = (app.clone(), args.clone());
    // Validation and the roots come first (400/403), then a place among the long jobs (503), as in Python.
    let (q, roots) = blocking(move || {
        let q = find_query(&a2)?;
        let map: HashMap<String, String> = a2.0.iter().rev().cloned().collect();
        Ok((q, a.with_guard(|g| search_roots(g, &map))?))
    })
    .await?;
    let permit = heavy_owned(&app).await?;
    let map: HashMap<String, String> = args.0.iter().rev().cloned().collect();
    let cancel = Cancel::from_query(&app, &map);
    if args.get("stream") != Some("1") {
        return blocking(move || {
            let _permit = permit;
            let mut matches = Vec::new();
            let sum = app.with_guard(|g| find_events(&app, g, &roots, &q, &args, cancel.as_ref(), |v| {
                matches.push(v);
                true
            }));
            let mut v = sum.map(|s| s.to_json()).unwrap_or_else(|| json!({}));
            v["matches"] = Value::Array(matches);
            Ok(ok(v))
        })
        .await;
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<String, std::io::Error>>(64);
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        app.with_guard(|g| {
            let sum = find_events(&app, g, &roots, &q, &args, cancel.as_ref(), |v| tx.blocking_send(Ok(match_line(&v))).is_ok());
            if let Some(s) = sum {
                let _ = tx.blocking_send(Ok(s.done_line()));
            }
        })
    });
    Ok(axum::response::Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "application/x-ndjson")
        .header("X-Accel-Buffering", "no")
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from_stream(super::search::tokio_stream_from(rx)))
        .expect("response"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_like_pathlib() {
        assert_eq!(ext_of("a.TXT"), "txt");
        assert_eq!(ext_of(".bashrc"), "");
        assert_eq!(ext_of("a.tar.gz"), "gz");
        assert_eq!(ext_of("noext"), "");
        assert_eq!(ext_of("a."), "");
    }

    #[test]
    fn dirname_like_os_path() {
        assert_eq!(parent_text("/a/b"), "/a");
        assert_eq!(parent_text("/a"), "/");
    }

    #[test]
    fn floats_like_python() {
        assert_eq!(py_float("1_000"), Some(1000.0));
        assert_eq!(py_float(" 2.5 "), Some(2.5));
        assert!(py_float("abc").is_none());
        assert!(py_float("1__0").is_none());
    }
}
