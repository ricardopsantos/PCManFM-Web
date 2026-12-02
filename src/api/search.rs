//! Name and content search: `/api/search-names` and `/api/search`, and the walk the other scans share (`src/api/nav.rs`).
//!
//! The walk is the Python edition's walk() over descriptors: breadth first, never following a link, every folder
//! opened beneath the search root with openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS), so a folder swapped for a link
//! mid-scan is skipped instead of followed.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::response::Response;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, ResolveFlags, Stat};
use serde_json::{json, Value};

use crate::api::files::{ctime, mtime};
use crate::api::ok;
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::fsops;
use crate::security::names::media_kind;
use crate::security::paths::{open_checked, realpath, Guard, Want};

type Params = Query<HashMap<String, String>>;

/// What tools rebuild on their own: left out of scans (only ever as folders).
pub const BUILD_ARTIFACT_DIRS: &[&str] =
    &["__pycache__", "node_modules", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".tox", ".ipynb_checkpoints"];

fn env_int(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

pub static MAX_RESULTS: LazyLock<usize> = LazyLock::new(|| env_int("PCMANFM_MAX_RESULTS", 500));

/// PCMANFM_SCAN_EXCLUDE: absolute paths, or bare folder names matched anywhere.
static SCAN_EXCLUDE: LazyLock<(HashSet<String>, HashSet<String>)> = LazyLock::new(|| {
    let raw = std::env::var("PCMANFM_SCAN_EXCLUDE").unwrap_or_default();
    let mut paths = HashSet::new();
    let mut names = HashSet::new();
    for x in raw.split(',').map(str::trim).filter(|x| !x.is_empty()) {
        let x = x.trim_end_matches('/');
        let x = if x.is_empty() { "/" } else { x };
        if x.starts_with('/') {
            paths.insert(x.to_string());
        } else if !x.contains('/') {
            names.insert(x.to_lowercase());
        }
    }
    (paths, names)
});

/// The (paths, names) a scan of `root` leaves out. Scanning from inside an excluded folder is an explicit request,
/// so nothing is left out there.
pub fn scan_skips(app: &App, root: &Path) -> (HashSet<String>, HashSet<String>) {
    let (ex_paths, ex_names) = &*SCAN_EXCLUDE;
    let mut paths = ex_paths.clone();
    let trash_parent = crate::api::trash::trash_root(app).parent().map(Path::to_path_buf).unwrap_or_default();
    for own in [app.settings.state_dir.clone(), trash_parent] {
        paths.insert(own.to_string_lossy().into_owned());
        if let Ok(r) = realpath(&own) {
            paths.insert(r.to_string_lossy().into_owned());
        }
    }
    let mut names = ex_names.clone();
    names.extend(BUILD_ARTIFACT_DIRS.iter().map(|s| s.to_string()));
    let excluded = root.ancestors().any(|p| {
        paths.contains(p.to_string_lossy().as_ref())
            || p.file_name().is_some_and(|n| names.contains(&n.to_string_lossy().to_lowercase()))
    });
    if excluded { (HashSet::new(), HashSet::new()) } else { (paths, names) }
}

/// The folders a search covers: `path` when given, else every readable allowlist entry not inside another one.
pub fn search_roots(g: &Guard, q: &HashMap<String, String>) -> ApiResult<Vec<PathBuf>> {
    match q.get("path").map(String::as_str) {
        Some(raw) if !raw.is_empty() => {
            let r = g.resolve(Some(raw), Perm::Read, false)?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_dir()) {
                return Err(ApiError::bad("not a folder"));
            }
            Ok(vec![r.path])
        }
        _ => {
            let mut roots: Vec<PathBuf> = g.folders.entries.iter().filter(|e| e.read).map(|e| e.path.clone()).collect();
            // The same folder listed twice (once per user, say) was scanned twice and every hit came back twice.
            let mut seen = HashSet::new();
            roots.retain(|r| seen.insert(r.clone()));
            Ok(roots.iter().filter(|r| !roots.iter().any(|o| o != *r && r.starts_with(o))).cloned().collect())
        }
    }
}

/// For a search typed letter by letter: each request carries its typing session (`sid`) and number (`seq`). A
/// request that finds a higher number already seen for its session has been superseded, and stops scanning.
pub struct Cancel {
    marker: PathBuf,
    seq: i64,
}

impl Cancel {
    pub fn from_query(app: &App, q: &HashMap<String, String>) -> Option<Cancel> {
        let sid = q.get("sid").map(String::as_str).unwrap_or("");
        if !(8..=32).contains(&sid.len()) || !sid.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return None;
        }
        let seq: i64 = q.get("seq").map(String::as_str).unwrap_or("0").trim().parse().ok()?;
        let marker = app.settings.state_dir.join("search-latest").join(sid);
        std::fs::create_dir_all(marker.parent()?).ok()?;
        let seen: i64 = std::fs::read_to_string(&marker).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        if seq > seen {
            let tmp = marker.with_file_name(format!(".{sid}.{}", fsops::temp_name("s").to_string_lossy()));
            std::fs::write(&tmp, seq.to_string()).ok()?;
            std::fs::rename(&tmp, &marker).ok()?;
        }
        Some(Cancel { marker, seq })
    }

    pub fn superseded(&self) -> bool {
        std::fs::read_to_string(&self.marker).ok().and_then(|t| t.trim().parse::<i64>().ok()).is_some_and(|s| s > self.seq)
    }
}

/// One entry a scan yields.
pub struct Found<'a> {
    /// The folder the entry is in, opened beneath the search root: read the entry through it, never by path.
    pub dir: std::os::fd::BorrowedFd<'a>,
    pub path: &'a Path,
    pub name: &'a str,
    pub st: &'a Stat,
}

#[derive(Default)]
pub struct ScanState {
    pub timed_out: bool,
    pub cancelled: bool,
    /// A root's entry budget ran out (timed_out also says so, as in Python).
    pub budget_out: bool,
}

pub struct Scan<'a> {
    pub app: &'a App,
    pub guard: &'a Guard<'a>,
    pub seconds: Option<f64>,
    pub entries: Option<i64>,
    pub scan: bool,
    pub cancel: Option<&'a Cancel>,
    /// prune(path, name, is_dir): leave out one more entry, and everything below it.
    pub prune: Option<&'a dyn Fn(&Path, &str, bool) -> bool>,
    /// A deadline shared with the caller, instead of one from `seconds`.
    pub until: Option<Instant>,
    /// Leave out what lies in a nested allowlist entry without read (the search roots do; a plain walk() does not).
    pub readable_only: bool,
}

impl Scan<'_> {
    /// _walk_roots(): every search root, an entry budget per root, one deadline for the whole scan. `each` sees the
    /// readable entries and returns false to stop.
    pub fn run(&self, roots: &[PathBuf], mut each: impl FnMut(&Found) -> bool) -> ScanState {
        let g = self.guard;
        let deadline = self.until.unwrap_or_else(|| Instant::now() + Duration::from_secs_f64(self.seconds.unwrap_or(self.app.settings.max_walk_seconds).max(0.0)));
        let mut state = ScanState::default();
        let entry_paths: HashSet<&Path> = g.folders.entries.iter().map(|e| e.path.as_path()).collect();
        let readable = |p: &Path| g.folders.match_entry(p).is_some_and(|e| e.read);
        let mut n: u64 = 0;
        for root in roots {
            let mut budget = self.entries.filter(|e| *e != 0).unwrap_or(self.app.settings.max_walk_entries);
            let (skip_paths, skip_names) = if self.scan { scan_skips(self.app, root) } else { Default::default() };
            let Ok(root_fd) = open_checked(g.folders, root, Want::Dir) else { continue };
            let mut queue: VecDeque<Vec<OsString>> = VecDeque::from([Vec::new()]);
            let mut stop = false;
            'walk: while let Some(rel) = queue.pop_front() {
                let dir = if rel.is_empty() {
                    match rustix::io::fcntl_dupfd_cloexec(&root_fd, 0) {
                        Ok(fd) => fd,
                        Err(_) => continue,
                    }
                } else {
                    let p: PathBuf = rel.iter().collect();
                    let how = ResolveFlags::NO_SYMLINKS | ResolveFlags::BENEATH;
                    match rustix::fs::openat2(&root_fd, &p, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty(), how) {
                        Ok(fd) => fd,
                        Err(_) => continue,
                    }
                };
                let Ok(list) = fsops::names(&dir) else { continue };
                let folder: PathBuf = std::iter::once(root.as_os_str()).chain(rel.iter().map(|s| s.as_os_str())).collect();
                // Whether this folder is readable, asked once per folder (each is listed once): a map keyed by the
                // folder's path cloned that path for every entry in it.
                let mut folder_readable: Option<bool> = None;
                for name in list {
                    let text = name.to_string_lossy();
                    if g.hidden_from_walk(&text) {
                        continue;
                    }
                    let Ok(st) = rustix::fs::statat(&dir, &name, AtFlags::SYMLINK_NOFOLLOW) else { continue };
                    let is_dir = FileType::from_raw_mode(st.st_mode as _) == FileType::Directory;
                    let path = folder.join(&name);
                    if is_dir && (skip_names.contains(&text.to_lowercase()) || skip_paths.contains(path.to_string_lossy().as_ref())) {
                        continue;
                    }
                    if self.prune.is_some_and(|p| p(&path, &text, is_dir)) {
                        continue;
                    }
                    budget -= 1;
                    if budget < 0 || Instant::now() > deadline {
                        break 'walk;
                    }
                    n += 1;
                    if let Some(c) = self.cancel {
                        if n % 1000 == 0 && c.superseded() {
                            state.cancelled = true;
                            return state;
                        }
                    }
                    let ok = !self.readable_only || if entry_paths.contains(path.as_path()) {
                        readable(&path)
                    } else {
                        *folder_readable.get_or_insert_with(|| readable(&folder))
                    };
                    if ok && !each(&Found { dir: std::os::fd::AsFd::as_fd(&dir), path: &path, name: &text, st: &st }) {
                        stop = true;
                        break 'walk;
                    }
                    if is_dir {
                        let mut next = rel.clone();
                        next.push(name);
                        queue.push_back(next);
                    }
                }
            }
            if stop {
                return state;
            }
            if budget < 0 {
                state.timed_out = true;
                state.budget_out = true;
            }
        }
        if Instant::now() > deadline {
            state.timed_out = true;
        }
        state
    }
}

/// entry_info(path) without a DirEntry, as /api/meta and search results describe one path.
pub fn entry_info_path(g: &Guard, path: &Path) -> Option<Value> {
    let lst = rustix::fs::lstat(path).ok()?;
    let is_link = FileType::from_raw_mode(lst.st_mode as _) == FileType::Symlink;
    let (mut broken, mut outside) = (false, false);
    let st = if is_link && realpath(path).is_ok_and(|t| !g.path_allowed(&t, Perm::Read)) {
        outside = true;
        lst
    } else if is_link {
        rustix::fs::stat(path).unwrap_or_else(|_| {
            broken = true;
            lst
        })
    } else {
        lst
    };
    let is_dir = FileType::from_raw_mode(st.st_mode as _) == FileType::Directory;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let media = if is_dir { None } else { media_kind(&name) };
    Some(json!({"name": name, "path": path.to_string_lossy(), "is_dir": is_dir, "size": st.st_size, "mtime": mtime(&st),
                "ctime": ctime(&st), "is_link": is_link, "broken": broken, "outside": outside, "media": media}))
}

/// fnmatch.fnmatchcase(): `*`, `?`, `[...]` and `[!...]`, matched against the whole name.
pub fn glob_regex(pat: &str) -> regex::Regex {
    let chars: Vec<char> = pat.chars().collect();
    let mut out = String::from("(?s)^");
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            '[' => {
                let mut j = i;
                if j < chars.len() && chars[j] == '!' {
                    j += 1;
                }
                if j < chars.len() && chars[j] == ']' {
                    j += 1;
                }
                while j < chars.len() && chars[j] != ']' {
                    j += 1;
                }
                if j >= chars.len() {
                    out.push_str("\\[");
                } else {
                    let body: String = chars[i..j].iter().collect();
                    i = j + 1;
                    let (neg, body) = match body.strip_prefix('!') {
                        Some(b) => (true, b.to_string()),
                        None => (false, body),
                    };
                    let mut class = String::new();
                    for ch in body.chars() {
                        if ch == '\\' || ch == '[' || ch == ']' || ch == '^' || ch == '&' || ch == '~' {
                            class.push('\\');
                        }
                        class.push(ch);
                    }
                    if class.is_empty() {
                        out.push_str(if neg { "." } else { "[^\\s\\S]" });
                    } else {
                        out.push('[');
                        if neg {
                            out.push('^');
                        }
                        out.push_str(&class);
                        out.push(']');
                    }
                }
            }
            _ => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out.push('$');
    regex::Regex::new(&out).unwrap_or_else(|_| regex::Regex::new("[^\\s\\S]").unwrap())
}

/// Text in one Unicode form (NFC) before it is compared: a name made on a Mac (or synced from one) is stored
/// decomposed, "a" + combining tilde, and must still match "ã" typed elsewhere, and the other way round.
/// ASCII is already in that form and is returned as is, without the work.
pub fn nfc(s: &str) -> std::borrow::Cow<'_, str> {
    use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization};
    if s.is_ascii() || is_nfc_quick(s.chars()) == IsNormalized::Yes {
        std::borrow::Cow::Borrowed(s)
    } else {
        std::borrow::Cow::Owned(s.nfc().collect())
    }
}

pub async fn search_names(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    blocking(move || {
        let needle = q.get("q").map(|s| nfc(s.trim()).to_lowercase()).unwrap_or_default();
        if needle.is_empty() {
            return Err(ApiError::bad("missing q"));
        }
        let glob = needle.contains(['*', '?', '[']).then(|| glob_regex(&needle));
        let cancel = Cancel::from_query(&app, &q);
        app.with_guard(|g| {
            let roots = search_roots(g, &q)?;
            let mut matches = Vec::new();
            let scan = Scan { app: &app, guard: g, seconds: None, entries: None, scan: true, cancel: cancel.as_ref(), prune: None, until: None, readable_only: true };
            let mut truncated = false;
            let state = scan.run(&roots, |f| {
                let name = nfc(f.name).to_lowercase();
                let hit = match &glob {
                    Some(re) => re.is_match(&name),
                    None => name.contains(&needle),
                };
                if hit {
                    if let Some(v) = entry_info_path(g, f.path) {
                        matches.push(v);
                    }
                    if matches.len() >= *MAX_RESULTS {
                        truncated = true;
                        return false;
                    }
                }
                true
            });
            Ok(ok(json!({"matches": matches, "truncated": truncated, "timed_out": state.timed_out, "cancelled": state.cancelled})))
        })
    })
    .await
}

static MAX_SEARCH_FILE_BYTES: LazyLock<u64> = LazyLock::new(|| env_int("PCMANFM_MAX_SEARCH_FILE_BYTES", 4 * 1024 * 1024) as u64);
static MAX_SEARCH_TOTAL_BYTES: LazyLock<u64> = LazyLock::new(|| env_int("PCMANFM_MAX_SEARCH_TOTAL_BYTES", 1024 * 1024 * 1024) as u64);

/// str.splitlines(): every line break Python knows, "\r\n" as one, no empty last line.
pub fn py_splitlines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = text.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let brk = matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
        if brk {
            out.push(&text[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' {
                if let Some((j, '\n')) = it.peek().copied() {
                    it.next();
                    end = j + 1;
                }
            }
            start = end;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// Python's str.strip() (whitespace as str.isspace() sees it), then the first `n` characters.
pub fn py_strip_cut(s: &str, n: usize) -> String {
    let ws = |c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f');
    s.trim_matches(ws).chars().take(n).collect()
}

/// A content-search event: one match, or the summary that ends the search.
pub enum Event {
    Match { path: String, line: usize, text: String },
    Done(Summary),
}

#[derive(Default)]
pub struct Summary {
    pub truncated: bool,
    pub bytes_capped: bool,
    /// Set while reading (the caller's cancel): json.dumps keeps the order keys were added in.
    pub cancelled_early: bool,
    pub files_scanned: u64,
    pub timed_out: bool,
    pub cancelled: bool,
}

impl Summary {
    pub fn to_json(&self) -> Value {
        json!({"truncated": self.truncated, "bytes_capped": self.bytes_capped, "files_scanned": self.files_scanned,
               "timed_out": self.timed_out, "cancelled": self.cancelled})
    }

    /// The stream's last line, as json.dumps({"done": True, **summary}) writes it.
    pub fn done_line(&self) -> String {
        let b = |v: bool| if v { "true" } else { "false" };
        let mut s = format!("{{\"done\": true, \"truncated\": {}, \"bytes_capped\": {}", b(self.truncated), b(self.bytes_capped));
        if self.cancelled_early {
            s.push_str(", \"cancelled\": true");
        }
        s.push_str(&format!(", \"files_scanned\": {}, \"timed_out\": {}", self.files_scanned, b(self.timed_out)));
        if !self.cancelled_early {
            s.push_str(&format!(", \"cancelled\": {}", b(self.cancelled)));
        }
        s.push_str("}\n");
        s
    }
}

impl Event {
    fn line(&self) -> String {
        match self {
            Event::Match { path, line, text } => format!(
                "{{\"path\": {}, \"line\": {line}, \"text\": {}}}\n",
                crate::security::guards::py_json_str(path), crate::security::guards::py_json_str(text)),
            Event::Done(s) => s.done_line(),
        }
    }
}

/// _content_matches(): reads at most MAX_SEARCH_TOTAL_BYTES in all; `emit` returns false when the client has gone.
fn content_search(app: &App, g: &Guard, roots: &[PathBuf], needle: &str, cancel: Option<&Cancel>, mut emit: impl FnMut(Event) -> bool) {
    use std::io::Read;
    let mut sum = Summary::default();
    let (mut matches, mut read) = (0usize, 0u64);
    let mut gone = false;
    let mut last_check = Instant::now();
    let scan = Scan { app, guard: g, seconds: None, entries: None, scan: true, cancel, prune: None, until: None, readable_only: true };
    let state = scan.run(roots, |f| {
        // The superseded check reads a marker file: at most every 100 ms, not once per entry.
        if let Some(c) = cancel {
            if last_check.elapsed() > Duration::from_millis(100) {
                last_check = Instant::now();
                if c.superseded() {
                    sum.cancelled_early = true;
                    return false;
                }
            }
        }
        if g.is_secret_file(f.path) {
            return true;
        }
        if FileType::from_raw_mode(f.st.st_mode as _) != FileType::RegularFile || f.st.st_size as u64 > *MAX_SEARCH_FILE_BYTES {
            return true;
        }
        // O_NOFOLLOW from the folder's own descriptor: a link swapped in after the walk saw a file is not followed.
        let fd = match rustix::fs::openat(f.dir, f.name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty()) {
            Ok(fd) => fd,
            Err(_) => return true,
        };
        // The first 8 KiB decide binary, and only a text file is read on: every binary file (a video, a disk image)
        // was read whole first, and counted against the byte budget, which then ended the search early.
        let mut file = std::fs::File::from(fd);
        let mut data = Vec::new();
        if (&mut file).take(8192).read_to_end(&mut data).is_err() {
            return true;
        }
        let binary = data.contains(&0);
        if !binary && file.take(*MAX_SEARCH_FILE_BYTES + 1 - data.len() as u64).read_to_end(&mut data).is_err() {
            return true;
        }
        read += data.len() as u64;
        if binary {
            if read > *MAX_SEARCH_TOTAL_BYTES {
                sum.bytes_capped = true;
                return false;
            }
            return true;
        }
        sum.files_scanned += 1;
        let text = String::from_utf8_lossy(&data);
        // Most files do not hold the needle: one pass over the whole text settles that, instead of normalising and
        // lowercasing a copy of every line. A needle without a line break that is in some line is in the whole text.
        let one_line = !needle.contains(|c: char| matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'));
        if one_line && !nfc(&text).to_lowercase().contains(needle) {
            if read > *MAX_SEARCH_TOTAL_BYTES {
                sum.bytes_capped = true;
                return false;
            }
            return true;
        }
        let path = f.path.to_string_lossy().into_owned();
        for (n, line) in py_splitlines(&text).into_iter().enumerate() {
            if nfc(line).to_lowercase().contains(needle) {
                matches += 1;
                if !emit(Event::Match { path: path.clone(), line: n + 1, text: py_strip_cut(line, 300) }) {
                    gone = true;
                    return false;
                }
                if matches >= *MAX_RESULTS {
                    sum.truncated = true;
                    return false;
                }
            }
        }
        if read > *MAX_SEARCH_TOTAL_BYTES {
            sum.bytes_capped = true;
            return false;
        }
        true
    });
    if gone {
        return;
    }
    sum.timed_out = state.timed_out || sum.bytes_capped;
    sum.cancelled = sum.cancelled_early || state.cancelled;
    emit(Event::Done(sum));
}

pub async fn search(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    let raw = q.get("q").cloned().unwrap_or_default();
    if raw.trim().is_empty() {
        return Err(ApiError::bad("missing q"));
    }
    let needle = nfc(&raw).to_lowercase();
    let stream = q.get("stream").map(String::as_str) == Some("1");
    let (a, q2) = (app.clone(), q.clone());
    // The roots are checked before the answer starts, so a refused path is a 403, not a broken stream.
    let (roots, cancel) = blocking(move || {
        let cancel = Cancel::from_query(&a, &q2);
        Ok((a.with_guard(|g| search_roots(g, &q2))?, cancel))
    })
    .await?;
    if !stream {
        return blocking(move || {
            let mut matches = Vec::new();
            let mut summary = None;
            app.with_guard(|g| {
                content_search(&app, g, &roots, &needle, cancel.as_ref(), |e| {
                    match e {
                        Event::Match { path, line, text } => matches.push(json!({"path": path, "line": line, "text": text})),
                        Event::Done(s) => summary = Some(s),
                    }
                    true
                })
            });
            let mut v = summary.map(|s| s.to_json()).unwrap_or_else(|| json!({}));
            v["matches"] = Value::Array(matches);
            Ok(ok(v))
        })
        .await;
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<String, std::io::Error>>(64);
    tokio::task::spawn_blocking(move || {
        app.with_guard(|g| content_search(&app, g, &roots, &needle, cancel.as_ref(), |e| tx.blocking_send(Ok(e.line())).is_ok()))
    });
    let body = axum::body::Body::from_stream(tokio_stream_from(rx));
    Ok(axum::response::Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "application/x-ndjson")
        .header("X-Accel-Buffering", "no")
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .body(body)
        .expect("response"))
}

pub fn tokio_stream_from(
    mut rx: tokio::sync::mpsc::Receiver<Result<String, std::io::Error>>,
) -> impl futures_util::Stream<Item = Result<String, std::io::Error>> {
    futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

#[cfg(test)]
mod tests {
    use super::{glob_regex, py_splitlines};

    #[test]
    fn splits_like_python() {
        assert_eq!(py_splitlines("a\nb\r\nc\rd\u{2028}e\n"), vec!["a", "b", "c", "d", "e"]);
        assert_eq!(py_splitlines("\n\nx"), vec!["", "", "x"]);
        assert!(py_splitlines("").is_empty());
    }


    #[test]
    fn globs_like_fnmatchcase() {
        assert!(glob_regex("*.txt").is_match("a.txt"));
        assert!(!glob_regex("*.txt").is_match("a.txt.bak"));
        assert!(glob_regex("a?c").is_match("abc"));
        assert!(glob_regex("[ab]x").is_match("bx"));
        assert!(!glob_regex("[!ab]x").is_match("bx"));
        assert!(glob_regex("[x").is_match("[x"));
        assert!(glob_regex("a.b").is_match("a.b") && !glob_regex("a.b").is_match("axb"));
    }
}

#[cfg(test)]
mod nfc_tests {
    use super::nfc;

    #[test]
    fn decomposed_and_composed_names_compare_equal() {
        let composed = "a\u{e7}\u{e3}o"; // ação, as typed on most keyboards
        let decomposed = "ac\u{327}a\u{303}o"; // ação, as a Mac stores it
        assert_ne!(composed, decomposed);
        assert_eq!(nfc(decomposed), nfc(composed));
        assert!(nfc("plain.txt").is_ascii());
        assert!(matches!(nfc("plain.txt"), std::borrow::Cow::Borrowed(_)));
    }
}
